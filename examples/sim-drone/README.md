# Simulated drone

A robot with no hardware: a drone over a small island, drawn from the drone's
own camera on the graphics chip, encoded to H.264 and flown from the ordinary
pilot page. It is meant as a public demo, and as an example of a Rust host that
makes its own video (`seyd_core::Agent`, no daemon).

```bash
examples/sim-drone/run.sh start     # build, start, keep it running
examples/sim-drone/run.sh status    # running here? online in the cloud?
examples/sim-drone/run.sh stop
examples/sim-drone/run.sh autostart # start it at every login (macOS); `autostart off` ends that
```

It is offline while the computer sleeps, and back within half a minute of waking.
With FileVault on, "login" means somebody has typed the password.

A new robot must be enrolled once before the hosted cloud accepts it
(`ENROL_TOKEN=… examples/sim-drone/run.sh enrol`), and needs a public grant
before people without an account can fly it. For a local cloud set
`SIGNAL_URL=ws://localhost:8080/ws SEYD_ALLOW_ANONYMOUS_PILOTS=1`.

## Flying

It takes off by itself when a driver joins. Arrows or drag move it, `Q`/`E`
turn, `R`/`F` climb and descend, Shift is fast, `L` lands, `T` takes off. A touch
screen has buttons for all of it but Shift. Moving sideways also turns it a
little, so that dragging alone is enough to get around. The orange ring is the next of ten. The first visitor flies and the
others watch.

The telemetry says `simulated: true`, which is how the page knows to say that
this drone is not a real one. The picture says so too.

The world has the colours of the landing page's scene (`docs/design.md`); they are
at the top of `src/world.rs`, and the light is in `src/shader.wgsl`.

## Rules it keeps

- **Commands** (`src/flight.rs`): only the four axes, `takeoff` and `land` are
  read. Numbers are clamped; anything malformed or over 512 bytes is dropped, and
  so is a command that is late or out of order. A visitor's clock may be wrong.
- **Silence**: a stick lasts 0.4 s, after which the drone stops. After 5 s without
  a word, or when the driver leaves, it lands, or waits just above trees, roofs
  and water.
- **Time**: a visit lasts ten minutes (`--max-minutes`), for the driver and for
  those who watch, and the driver sees the last minute counted down. Then the
  robot ends the session (`Agent::end_session`, ADR 0015). Whoever connects again
  may fly again, if nobody else is.
- **Coming back**: a driver who returns within 30 s goes on from where the drone
  is, so that a phone may change network. After that the next one starts at the pad.
- **Phones**: it asks for WebRTC first (`prefer_webrtc`, ADR 0014), because on an
  iPhone the QUIC attempt costs 10 s.
- **Video** (`src/video.rs`): keyframes when Seyd asks for one, the bitrate Seyd
  asks for up to 3.5 Mbps, no B-frames.
- **Idle**: it draws and encodes only while someone watches.

It opens no camera, microphone or file while it runs. The world is made from
numbers at the start (`src/world.rs`), the same each time.

`--picture out.ppm --at 110,40,190,40` draws one picture from a place (x, height,
z, heading) without connecting to anything.

The crate stands outside the workspace, so that `wgpu` and `openh264` stay out of
Seyd's build. CI does not build it. Before changing it, run in this folder:

```bash
cargo test --release --target-dir ../../target
cargo clippy --release --target-dir ../../target --all-targets -- -D warnings
```
