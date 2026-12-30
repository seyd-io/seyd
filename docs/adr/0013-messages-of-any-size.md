# ADR 0013 — Messages of any size, and messages that must arrive

**Status:** accepted 2026-12-30. Built 2026-12-30.

## Context

A sensor or command message is one datagram today (`docs/protocol/chunks.md`),
which leaves roughly 1,200 bytes. That is right for a joystick and wrong for
most of what else a robot network carries:

- **It does not fit.** A map, a laser scan, a camera calibration or a parameter
  list is larger than a datagram. `seyd_push_message` answers `SEYD_OK` and the
  message is dropped below it, without a word to anyone.
- **It must arrive.** A mode switch or a "take a photo" is sent once. Losing it
  is not like losing one of thirty joystick positions a second. `send()` in
  `@seyd/core` accepts `{reliable: true}` and ignores it.
- **It was sent before the operator came.** A map published at boot is never
  seen by an operator who connects an hour later. ROS 2 and DDS systems count
  on this ("transient local").

The ROS 2 node and the DDS adapter (PLAN.md items 34 and 38) cannot be built
honestly without all three. PLAN.md §1.5 and §2.3 sketched one reliable stream
per channel; this record settles it and adds the parts the sketch left out.

Three facts about the code shape the answer:

- quinn writes queued datagrams into a packet before stream data, so a stream
  cannot get ahead of a video chunk that is waiting.
- It can still hurt video. A stream takes whatever the congestion window has
  left, fills the queue in the network, and the round trip grows for
  everything. The rate controller reads that as congestion and lowers the
  video. "Streams go last" is not enough; they need a budget.
- The relay (ADR 0010) forwards binary frames as they are, and both of its
  endpoints ignore a frame kind they do not know.

## Decision

### 1. The robot declares how a channel delivers

Delivery belongs to the channel, not to the message, because it follows from
what the data means and because both ends must know it before the first message.

| `delivery` | For | Behaviour |
|---|---|---|
| `latest` (default) | joystick, position, laser scan | Newest wins. A lost message is not sent again, and an old one never delays a new one. |
| `every` | mode switch, photo, log line, parameter | In order, each one, for as long as the session lives. |

Sensor channels may also set `retain = true`: the agent keeps the last message
and gives it to each pilot who joins. Command channels may not; a command must
never be replayed to a robot. To a pilot that reads streams, a retained channel
uses them for every message, also small ones (settled in step 4): a map that
changes once an hour and is lost once would be wrong for an hour.

`{reliable}` is removed from `send()`. It has never done anything.

### 2. Small and `latest` stays a datagram; everything else is a stream

- **`latest`, fits in one datagram:** exactly as today, byte for byte.
- **`latest`, too large** (over 1,350 bytes, or over what the path takes): one
  unidirectional QUIC stream per message. The sender holds only the newest
  waiting message; the one being sent is allowed to finish. It is reset only
  when a newer message has gone as a datagram, because the receiver would then
  drop it anyway. (First written as "a newer message resets an unfinished older
  one"; changed in step 3. A channel that produces faster than its budget,
  which a laser scanner easily does, would then never deliver anything.) The
  receiver delivers whole messages only, and drops one that is older
  than the newest delivered. Sequence numbers are shared with the datagrams, so
  a channel may mix sizes. (On an `every` channel they count from 1 in each
  session, so that the first message already shows whether any are missing.)
- **`every`:** one long-lived unidirectional stream per channel and direction,
  whatever the size. One channel waiting for a lost packet holds up no other.

Each stream starts with two bytes, `version = 1` and `channel_id`, followed by
messages:

```
bytes 0-3    seq        u32 BE  per channel and direction; its low 16 bits are the datagram frame_id
bytes 4-7    send_ts    u32 BE  as in ADR 0001
bytes 8-11   length     u32 BE
bytes 12+    payload
```

The datagram header of ADR 0001 does not change.

### 3. Messages have a budget, so video keeps its pace

Stream bytes leave the robot through a token bucket per session: **20 % of the
profile's bitrate ceiling**, with a floor of 100 kbps. It follows the controller
down when the link narrows. While video is queued, streams wait. The video's
own target is reduced by what streams actually use, so the two together stay
inside the ceiling the customer set.

Two limits to that, settled in step 3. The controller subtracts the most that
messages used in any of the last 5 s, and only asks the encoder for a move of
10 % or more, so a rare message does not make the picture swing. And a wait for
the video queue ends after 200 ms, so that messages still crawl on a link that
is always full. What a pilot sends is not budgeted: there is no video in that
direction.

At `balanced` that is 600 kbps: a 50 kB scan takes 0.7 s and a 1 MB map about
13 s. That is slow by choice. A robot with no video channel has nothing to
protect and gets the whole ceiling. The share is one setting, `message_share`.

### 4. Everything is bounded, and nothing is lost in silence

- `max_message_bytes` per channel, default 1 MiB, at most 16 MiB. The receiver
  enforces it from the length field before it allocates.
- An `every` channel queues at most 4 MiB, or two of its largest messages if
  that is more, for each session. A slow observer cannot hold back the driver
  or fill the robot's memory. On overflow the queue is discarded, its stream is
  reset and a new one is opened; the receiver sees the jump in `seq` and raises
  a **gap** event with the number of messages missed.
- `push_message` and `send` say no when a message is over the limit, instead of
  dropping it. In C that is a new status code. `send` also says no when the
  queue is full. `push_message` cannot: it feeds one queue per pilot, and one
  slow observer must not make the robot stop sending to the driver. There the
  overflow is a gap event at both ends (settled in step 2).
- QUIC's own send buffer is limited to 512 KB per session. At its default of
  10 MB it would hide more messages than the queue above it holds, and make
  both the limit and the count of undelivered messages meaningless.

### 5. What "every" does not promise

- **It ends with the session.** What was not delivered when a link died is not
  sent on the next one, and the sender is told how many were outstanding.
  Replaying commands into a robot that has moved on is worse than losing them.
- **It is not proof that the robot acted.** Delivery to the agent is not
  execution. The robot reports its mode on a sensor channel, and the operator's
  screen shows that, never the button.
- **It must not carry motion.** Drive commands on `every` would arrive late, in
  a bunch, after a stall. Command channels therefore have `max_age_ms`: the
  agent drops a command that is older on arrival, and reports it as a gap to
  the host and to the pilot, which would otherwise believe it had arrived. The default is off for `latest`
  and 2,000 ms for `every`.

  How age is known, settled in step 4: the agent has no clock offset, only the
  pilot computes one. But every `ping` carries the pilot's clock, so the least of
  (time of receipt − `t1`) over the last five is the offset plus the fastest
  recent trip, and age is counted from there. It needs no protocol change and
  works with older pilots. It is measured when a message starts to arrive, so a
  large one is not too old for being large. The error after a stall is at most
  about a second, and a laptop that slept with its clock stopped has its commands
  dropped for about five.

Only the driver's command streams are read. An observer's are reset at once,
the same rule as for datagrams (ADR 0012).

### 6. Old and new versions work together

- The robot adds `delivery`, `retain` and `max_message_bytes` to a channel in
  `announce` and `welcome`. The pilot adds `"streams": 1` to `hello`.
- To a pilot that did not say so, the agent opens no stream. Datagram-sized
  messages on `latest` and `every` channels go as datagrams, as they do today;
  larger ones are counted and logged.
- A pilot that sees no `delivery` on a channel is talking to an older robot,
  sends datagrams only, and `send` refuses what does not fit.
- The relay gets frame kind `3`: `[3, stream number u32, flags u8, bytes]`,
  with flags for end and reset. Over the relay, which is TCP, a large message
  is cut into 16 kB pieces so that video goes between them.

### 7. The surfaces

| Surface | Change |
|---|---|
| `seydd.toml` | `delivery`, `retain`, `max_message_bytes`, `max_age_ms` per channel; `message_share` per agent |
| `seydd` inputs and outputs | `tcp://` beside `udp://`, each message preceded by its length as u32 BE, because a UDP datagram cannot carry more than 64 kB. The daemon listens for an input and connects for an output; a command nobody takes is dropped and reported, never kept |
| C ABI | `seyd_channel_set_message_options(agent, channel, &options)`, `seyd_set_on_message_gap` and `seyd_set_message_share` before start, and the status `SEYD_ERR_TOO_LARGE`. All appended; `seyd_channel_config` and `seyd_callbacks` keep their layout, so ABI version 1 stands (ADR 0004) |
| Python | keyword arguments on `add_channel` and `Agent`, `on_message_gap`, `MessageTooLarge` |
| Rust | fields on `ChannelSpec`, `AgentEvent::MessageGap` |
| `@seyd/core` | `delivery` on `ChannelInfo`, a `message-gap` event, `send` returns `false` when refused |

## Alternatives considered

- **Split large messages into datagrams with repair data, as video does.** The
  code exists, and it repairs without a round trip. But one unrepairable piece
  loses the whole message: at 5 % loss a 1 MB message is about 130 blocks, each
  of which must survive. Worth it for video, where the next frame replaces a
  lost one; not for a map.
- **One reliable stream for all messages.** Simplest, and it brings back the
  fault §1.5 of the plan set out to remove: a lost piece of a map delays the
  mode switch behind it.
- **Choose per message, as the unused `reliable` option did.** More flexible,
  but the two paths can overtake each other on one channel, and a ROS 2 topic
  has one setting for the whole topic anyway.
- **Our own acknowledgements and resending over datagrams.** QUIC already does
  this, tested by far more people than we have.
- **Adopt MoQ** (ADR 0003). Its one-stream-per-object model is the same idea as
  the large `latest` message here, so an adapter stays possible.

## Consequences

- Item 34 can map ROS 2 settings directly: best effort to `latest`, reliable to
  `every`, transient local to `retain`.
- `seyd-transport` must accept and open unidirectional streams, in both the
  WebTransport and the relay backend. This is the largest piece of new code.
- The rate controller gains a second consumer of the link. Its tests must cover
  a video stream sharing with a busy message channel.
- Message payloads stay opaque bytes. Seyd still inspects nothing.

## How we will know it works

With `tools/link-shaper.py` at 5 % loss and 40 ms round trip, and a 30 fps
video running:

1. A 1 MB message arrives intact from each SDK while the video's p95 frame
   interval grows by less than 10 %, compared with the same run without it.
2. 1,000 mode switches on an `every` channel arrive once each and in order.
3. A 100 kB message every 100 ms on a `latest` channel, far more than the
   budget, does not grow the queue, and what arrives is always whole.
4. A pilot that joins late gets the retained map, and nothing on a command
   channel is ever replayed.
5. An old pilot with a new robot, and the reverse, still drive.

### What was measured (2026-12-30)

One laptop, headless Chrome, 720p at 30 fps on the `balanced` profile. The direct
path went through a proxy that lost 5 % of the packets at random and added 20 ms
each way, without a rate limit; `tools/link-shaper.py` limits the rate and has no
random loss. The relay row went through the hosted relay, without added loss.
Windows with and without a 1 MB message alternated in one session.

| Robot | p95 frame interval without | with 1 MB message | Time per 1 MB |
|---|---|---|---|
| C | 61.3 ms | 44.6 ms | 21, 23 s |
| Python | 65.2 ms | 61.5 ms | 19, 22 s |
| `seydd` | 63.9 ms | 55.6 ms | 20, 18 s |
| `seydd`, second run | 44.8 ms | 42.3 ms | 19, 18 s |
| C, over the relay | 41.3 ms | 41.5 ms | 15, 14 s |

1. Holds: every message was whole, and p95 grew by 0.5 % at most. The lower
   values with a message are not a gain. p95 sits between one and two frame
   intervals at this loss and moves by 20 ms between equal windows.
2. Holds from C, Python and `seydd`: 1,000 of 1,000, in order.
3. Holds: 100 kB every 100 ms delivers 4 or 5 whole messages in 9 s, never an
   older one after a newer one, with p95 at 61.8 and 65.7 ms against 64.2 and
   64.8 ms without.
4. Holds from C, Python and `seydd`.
5. Holds: this browser SDK against a `seydd` built before this record, and the
   pilot page deployed before it against this `seydd`.

p95 does not show rare freezes. Both `seydd` runs had some, of 0.6 to 1.9 s, with
and without a message under way (in the second run four without and one with), so
they are not laid at the messages' door, and their cause is still open.

## Build order

1. Streams in `seyd-transport` and the relay, with tests, unused. *Done.*
2. `every` from robot to pilot and back, with limits and gap events, and the
   `delivery` and `max_message_bytes` keys in `seydd` and Rust. *Done.*
3. Large `latest` messages, the budget and the controller change. *Done.*
4. `retain`, `max_age_ms`, and the TCP input and output in `seydd`. *Done.*
5. C and Python, then the five checks above. *Done.*

Each step brings the documentation and the integration skill for what it exposes.

## Settled with the owner (2026-12-30)

1. Messages may use 20 % of the bitrate ceiling by default.
2. A command on an `every` channel that is more than 2 s old on arrival is
   dropped by default.
3. Undelivered commands die with the session.

Left for later: a **deadline** on the receiving end, so a developer can act when
a periodic message stops coming. It is a different question from `max_age_ms`
(this message is too old) and the gap event (messages were skipped): nothing
arrives, so nothing here fires. PLAN.md item 42.
