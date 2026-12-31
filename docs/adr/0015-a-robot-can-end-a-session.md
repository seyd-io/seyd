# ADR 0015 — A robot can end a session, and say why

**Status:** accepted 2026-12-31.

## Context

A public demo robot needs a time limit, so that one visitor cannot keep the
controls all day. The robot's program had no way to end a session: only the
pilot, the cloud or a dead connection could. Closing the connection from the
robot would not have worked either, because the pilot SDK takes that for a
network failure and connects again within seconds, back into the driver's place.

## Decision

1. **`Agent::end_session(signal_id, reason)`** in `seyd-core`. `signal_id` is the
   one from `SessionStarted`; `reason` is a short word the program chooses.
2. **The pilot is told on the control stream**: `ended {reason}`. The robot then
   waits for the pilot to hang up, and closes the session itself after 1 s. This
   is the same on QUIC, WebRTC and the relay.
3. **Commands stop counting at once**, not when the connection closes. A pilot
   that ignores the message drives nothing.
4. **The pilot SDK does not reconnect by itself.** The session goes to `closed`
   and emits `ended` with the reason. Starting again is a person's choice, and
   needs a new session with a fresh token.
5. **It is not a ban.** Whoever may drive the robot may start a new session, as
   driver if the place is free. Keeping someone out is authorization, and that is
   the cloud's (ADR 0007).
6. **When to end a session is the program's business.** Seyd has no time limit
   setting. `examples/sim-drone` keeps its own clock.

## Consequences

- A pilot from before this ADR ignores `ended`, sees the connection close a
  second later, and reconnects as after any drop.
- Only Rust hosts have the call so far. C, Python and `seydd` follow with the
  other settings the SDKs do not share yet (PLAN.md item 33).
- Watchers do not move up when the driver's session ends, because a role is fixed
  when the session is offered (`signal-v2.md`). They must connect again.
