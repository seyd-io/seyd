# ADR 0017 — Two-way sound

**Status:** proposed 2027-01-01. The owner has decided that the product gets
two-way sound. How, below, is a proposal. Nothing is built.

## Context

Seyd carries pictures, messages and commands, and no sound. An operator of a
telepresence robot has to hear and be heard: a visitor in a museum, someone who
works through a robot from home, a rescuer talking to a person who is stuck.
Elsewhere sound is a sensor: a motor that strains, a pump that knocks.

WebRTC (ADR 0014) already has what makes sound hard: a buffer that hides uneven
arrival, a codec that hides losses, echo cancellation in every browser. Building
that for our own transport would be a large job with a worse result.

## Decision (proposed)

1. **Sound is a channel of its own kind, `audio`,** beside `video`, `sensor` and
   `command`, with a direction: from the robot, to the robot, or both. At most one
   each way in the first version.
2. **It travels over WebRTC only.** On QUIC and the relay the session works as
   before, without sound, and the SDK says so; a page never shows a microphone that
   leads nowhere.
3. **No transcoding, as with video.** The robot hands over encoded sound and gets
   encoded sound back. Opus is the normal format. G.711 (PCMU and PCMA), which
   browsers must support and many IP cameras can send, is passed on as it is. AAC is not
   supported: browsers do not take it over WebRTC.
4. **The driver speaks, everyone hears.** Sound to the robot follows the same rule as
   commands: only from a driver whose pass the robot has checked, and dropped by the
   robot otherwise.
5. **The microphone is off until the operator turns it on,** and the page shows when
   it is on. The robot's program is told when somebody starts and stops speaking, so
   it can show a light.
6. **Sound comes before video.** It takes about 30 kbps and is set aside before the
   video bitrate is decided. On a failing link the picture gives way first.
7. **Echo at the robot belongs to the robot.** The browser cancels it on the
   operator's side. Loudspeaker and microphone on the robot are hardware we do not
   see, so the guide explains it, with a tested example.

## What an integrator sees

| Where | In | Out |
|---|---|---|
| `seydd` | RTP with Opus or G.711 on a UDP port | The operator's voice as RTP on another |
| Rust, C, Python | push an encoded frame | an event or callback with an encoded frame |
| `@seyd/core` | robot's sound as a `MediaStreamTrack` | `setMicrophone(on)` |
| `<seyd-video>` | a mute button | a talk button, shown to the driver if the robot takes sound |

An example robot uses GStreamer for microphone and loudspeaker, so that nobody has
to write sound code to try it.

## What it costs

- A change to the public C interface, Python, `seydd.toml` and signaling
  (`channels` gets a new kind). Older pilots must ignore a kind they do not know;
  to be tested before it is released.
- Browsers refuse to play sound before the visitor has touched the page, iPhones
  most strictly. The player needs a clear "turn on sound".
- A microphone near people is a privacy matter. The guide says that they must be
  told, and sound is off in every default.

## Build order

1. Robot to operator, Rust and `seydd`, with a test tone that a browser test hears.
2. Operator to robot, with the driver rule tested from an observer.
3. C and Python, the player's buttons, guides and the integration skill.
4. On real hardware: echo, and the delay from voice to ear. Measured before any
   number is quoted.

*Done when* a driver on an iPhone and a person beside the robot hold a conversation,
an observer hears both and cannot speak, and a robot without sound behaves exactly as
today.

Open: whether observers hear the operator, as "done when" assumes, or only the robot.
