# The operator's side without a browser: `seydd pilot`

For an operator who already has software (a ground station, a control room, a
joystick script, a recorder) that expects the robot on its own network. The same
binary as the robot's daemon, in another mode: the robot's channels come out of
local sockets, and commands go in the same way. Docs: `/docs/pilot/without-a-browser/`.
Example: `examples/operator/operator.toml`. Every key: `seydd-config.md`, "The
operator's file". Choose a web page instead when there is no such software.

```toml
[operator]
robot_id   = "my-robot"
signal_url = "wss://…/ws"              # the robot's own
# api_key_file = "/etc/seyd/api.key"   # or SEYD_API_KEY; session.create scope; not for public robots
# drive = false                        # only watch
# relay = false                        # refuse the cloud relay

[[channel]]                            # matched by name; the robot says the kind
name   = "main"                        # video: RTP, as the camera encoded it
output = "rtp://127.0.0.1:5600"
sdp    = "camera.sdp"                  # for ffplay, VLC, GStreamer

[[channel]]
name   = "position"                    # sensor: udp:// or tcp:// (u32 length, then the message)
output = "udp://127.0.0.1:5602"

[[channel]]
name  = "drive"                        # command: one datagram, one command
input = "udp://127.0.0.1:5610"

[status]
udp = "127.0.0.1:5699"                 # JSON per datagram
```

`seydd pilot --config operator.toml`. Start with no `[[channel]]` at all to read the
robot's channels in the log.

## Rules

- **Show the operator the status.** `{"type":"session","state":"connected","role":…,"path":…,"relayed":…}`:
  a `relayed` that is not null is the reason why the cloud carries the session, and the
  operator must see it. Also `disconnected` (it retries by itself), `ended` (the robot sent
  this side away; the daemon exits), `silence` and `message-gap`.
- **A command `input` has no password.** Keep it on `127.0.0.1`; anywhere else, say in the
  plan who can reach it.
- **Commands at an even rate, and a `deadline_ms` at the robot.** The daemon never repeats
  or keeps one, so that the robot notices when the operator's software stops.
- **Do not promise ROS 2 or DDS discovery.** They find each other by multicast and open
  ports of their own; this mirrors sockets, not a network. Choose topics, and write a
  small program on each side that passes their messages to a channel (`robot-daemon.md`).
- **Open the player before the session**, or it waits for a keyframe, up to `maxGopMs`.
- H.264 and H.265 only; not MJPEG. One daemon per robot. A robot older than ADR 0019 is
  reached only through the relay, and the log says to update it.

## In Rust: `seyd_core::Pilot`

`packages/seyd-core/examples/minimal_pilot.rs`. `Pilot::start(PilotConfig)` returns a handle
and a receiver of `PilotEvent`:

| Event | What a host does |
|---|---|
| `Connected` | Note `role`, `channels`, and show `relayed` when it is set |
| `Disconnected` | Show `reason`; the next attempt comes by itself |
| `Ended` | The robot ended it. The last event; start again only if a person asks |
| `Frame` | Hand `data` to a decoder. `after_gap`: pictures before it are missing |
| `Message` | A sensor message |
| `MessageGap` | `skipped`, `not-sent` or `too-old`: messages that will not come |
| `Silence` | A sensor passed its deadline, or is back |

`send(channel, payload)` refuses when not connected, not driving, unknown or too large.
`stop()`, or dropping the handle, tells the robot at once. Not available in C or Python.

## Verify

1. The log says `connected, directly`. `RELAYED` names a network problem: `networking.md`.
2. The picture opens from the SDP file and moves.
3. A command sent to the port arrives at the robot.
4. Close the operator's software while driving: the robot does its stop within the deadline.
