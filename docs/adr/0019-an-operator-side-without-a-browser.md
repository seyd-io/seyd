# ADR 0019: An operator side without a browser

**Status:** accepted, 2027-01-01. Built.

## Context

Until now a pilot was a web page. Many teams already have the software they drive
with: a ground station, a control room, a joystick program, a recorder. It expects the
robot on the same network and speaks UDP and RTP. To use Seyd they had to rebuild it
as a web page, or write a bridge through one.

On the robot, `seydd` solves the same problem from the other side: programs that know
nothing about Seyd talk to it over local sockets.

## Decision

**The operator's side is a Rust library, `seyd_core::Pilot`, and a mode of the daemon
on top of it, `seydd pilot`.** What comes out of the robot's channels comes out of
local sockets, and what goes into local sockets comes out at the robot.

- **The same split as on the robot.** `Pilot` owns the session: the token, signaling,
  the race between addresses, the relay, putting pictures together, loss reports,
  reconnecting. A host gets `PilotEvent`s. `seydd pilot` owns a TOML file and sockets.
- **Same binary.** One thing to build, install and explain, and the sockets and framing
  are shared with the robot's side.
- **Bare QUIC, ALPN `seyd/2`, on the robot's existing port.** HTTP/3 and WebTransport
  are there for browsers. Chunks, control messages and message streams are unchanged:
  only what WebTransport puts in front of them is gone. The robot tells the two apart
  by the protocol agreed in the handshake, and everything above sees the same session.
- **The certificate is pinned** by the SHA-256 in the offer, as in the browser. The
  handshake signature is checked too: the hash alone is public.
- **The rules of the browser's pilot hold.** Direct first and the relay last, always
  said with its reason. One driver. A session the robot ended is not resumed. A lost one
  is, with its place (ADR 0016).
- **Channels are matched by name**, and the robot says what kind each is. A name or
  direction that does not fit is an error in the log, and the other channels work.
- **Commands are not repeated or kept.** If the local program stops, the robot hears
  nothing, and its deadline (ADR 0018) does its work. The daemon would hide exactly the
  failure the deadline is for.
- **Video leaves as RTP** (RFC 6184, RFC 7798) without being decoded and without being
  held for smoothness: the player has a buffer of its own. A missing picture is a gap in
  the numbering. Motion JPEG is not sent on.

WebRTC (ADR 0014) is not used here. It was added for the browsers that lack
WebTransport, and a program has no such limit.

## Consequences

- An older robot refuses `seyd/2`. The pilot says that the robot must be updated, and
  uses the relay, which works with every version.
- A network that lets through only WebRTC or TURN traffic leaves the relay.
- **This mirrors sockets, not a network.** ROS 2 and DDS find each other by multicast and
  open ports of their own, so putting their UDP ports here does not join two domains.
  Pick topics and pass their messages; an adapter that does it is PLAN 34 and 38.
- Whoever reaches a command `input` can drive. It has no password, so it belongs on
  `127.0.0.1`.
- A player opened in the middle of a session shows nothing until the next keyframe, up to
  `maxGopMs`. Opened first, it does not wait.
- `Pilot` is Rust only. C and Python can follow when somebody needs them.

## Checked

On one machine, through a local cloud, with an H.264 source, a sensor at 20 Hz and
commands at 10 Hz: ffmpeg played the RTP at 30 pictures per second. The script that sent
commands was closed, and the robot got its stop message 0.4 s later with a deadline of
0.5 s. With no usable address the session went over the relay after 10 s and said why.
Not yet tried between two networks.
