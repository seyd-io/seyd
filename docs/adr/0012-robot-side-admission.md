# ADR 0012 — The robot decides who gets in

**Status:** accepted 2026-12-28.

## Context

ADR 0007 gives pilots a short-lived ES256 session token and says the robot
verifies it. The agent did not: `hello.token` was parsed and ignored, and a
`session_id` the cloud had never announced was admitted as an observer. Any
peer that could reach the QUIC port could watch, change the robot's QoS
profile and use up `max_sessions`. Driving needed an announced session, but
nothing on the robot tied that session to a token for this robot.

## Decision

1. **Only announced sessions.** A `hello` whose `session_id` the cloud did not
   announce (`pilot-connecting`, `relay-open`) is refused with
   `unknown-session`. An announcement lasts 30 s, admits one session, and dies
   with `session-revoked`. The robot waits up to 3 s for it, because the pilot's
   offer and the robot's announcement travel on different sockets and a LAN
   pilot can win that race.
2. **The robot verifies the token itself**, on direct and relayed sessions
   alike: ES256 only, signed by a key in
   `/.well-known/seyd-session-jwks.json` on the origin of its own `signal_url`,
   `aud` equal to its robot id, `scope` either `drive` or `observe`. Keys are
   fetched at start and again when a token names an unknown one.
3. **The lesser of the two wins.** A pilot drives only if the cloud announced a
   driver *and* the token's scope is `drive`; otherwise it observes.
4. **It fails closed.** With no token, or no key to check it with, there is no
   session. `iss` is not checked: the key set already comes from the one cloud
   this robot belongs to, and a robot has no other source for the expected value.
5. **A token is accepted for one hour past `exp`.** The SDK presents the same
   token whenever it re-races after a dropped link. Enforcing five minutes to
   the second would lock a driver out of a moving robot at the first network
   blip. The cloud enforces `exp` exactly when a pilot signs in; an hour is the
   longest a hosted signaling connection lives before it must sign in again.
6. **Only the driver may `set-qos`.** The profile belongs to the robot and is
   shared by every session. An observer gets a `qos-ack` with the profile in
   force and `publisher: "unavailable"`.
7. **Development clouds need an explicit switch.** A cloud that accepts pilots
   without tokens needs `[agent] allow_anonymous_pilots = true`, or
   `SEYD_ALLOW_ANONYMOUS_PILOTS=1` for any host; the C config struct is frozen
   by the ABI. Rule 1 still applies.

## Consequences

- No wire format, signal message or C ABI change. `hello.token` was always sent
  by `@seyd/core`. A pilot that sent none stops working.
- The control stream's `denied` has new reasons (docs/protocol/control-stream.md).
  `@seyd/core` reports them as `token-rejected` instead of a network failure.
- `seyd-core` now depends on `reqwest` and `ring`, both already used by `seydd`.
- A revoked person's token stays usable at the robot for up to an hour if the
  cloud still announces a session for it. Ending access at once is the cloud's
  job, through `session-revoked`.
- A robot whose clock is more than an hour fast refuses everyone. Its
  certificate would already be failing in the pilot's browser.
