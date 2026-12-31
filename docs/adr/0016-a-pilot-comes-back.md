# ADR 0016 — A pilot that loses its connection comes back by itself

**Status:** accepted 2026-12-31.

## Context

Reported from an iPhone on the public drone. After the page had been in the
background, it said "No direct connection" and then "Not authorised for this
robot". After a change from Wi-Fi to 5G in flight, it took long to come back, and
the drone had started over from its pad. Four causes:

1. **The token was fetched once** and lives five minutes. Every reconnect after
   that was refused.
2. **Nobody tells a page that its network changed.** The connection goes silent,
   and the transport gives up after 10 s.
3. **A drop was treated as a failure**: an error box and 15 s of waiting.
4. **The pilot's own dead session held the driver's place**, so it came back to
   watch, and the robot saw the driver leave.

## Decision

1. **`getToken`** in `SeydSessionOptions`, and as a property on `<seyd-video>`:
   asked before every connection to signaling. `token` stays, for a session that
   need not outlive it.
2. **2.5 s without a word from the robot ends the connection** at the pilot. The
   robot answers a ping every second, so that is two lost answers and some margin.
   The robot's own limit stays 10 s.
3. **A session that worked for 5 s and drops is started again at once**, with
   state detail `reconnecting` and no `p2p-failed`. If that attempt fails, it is a
   failure as before. The same when the page wakes up, or the browser says it is
   online again.
4. **`resume`**: each `offer` carries a secret key, and a pilot that sends it with
   `connect` replaces its own session (`docs/protocol/signal-v2.md`). A session id
   would not do: the robot list shows it, so anyone could take the wheel.
5. **A signaling server that refuses a token does not end a live session**, which
   does not need the server.

A robot sees one driver leave and one join, with less than a second between them on
a good network. What it does in between is its own: ADR 0015's rule that the robot
ends a session for good is unchanged, and so is each robot's own stop when commands
cease.

## Measured

A headless browser against the simulated drone on one machine, with every existing
connection made silent and only new ones working: flying again as driver 3.1 and
3.2 s after the change, over WebRTC and over QUIC, and 2 s after a page that had
slept for 14 s woke up. On a mobile network, the time to reach the servers comes on top.

## Consequences

- A link that is silent for between 2.5 and 10 s used to survive. Now the pilot
  reconnects, and may find the way back a little later than it would have by waiting.
- The robot's program gets `SessionEnded` and `SessionStarted` where it had one long
  session. One that starts a job over with each driver should wait a while; the
  simulated drone waits 30 s.
- Changing path without a new session (QUIC connection migration, ICE restart) would
  be faster still. Browsers do not offer the first for WebTransport; the second is
  possible later, for WebRTC only.
