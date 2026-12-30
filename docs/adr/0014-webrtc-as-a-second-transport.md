# ADR 0014 — WebRTC as a second direct transport

**Status:** proposed 2026-12-30. Nothing is built. Step 1 below measures; the
rest depends on what it shows.

## Context

Seyd reaches the browser with WebTransport over QUIC and carries video in its
own format: datagrams, Reed-Solomon repair data, its own reassembly and pacing.
That was chosen partly on two claims about WebRTC that do not hold:

- *It needs a second encoding.* It does not. A robot can send its H.264 as is;
  GStreamer's `webrtcsink`, LiveKit and others do.
- *Its jitter buffer costs 50 to 200 ms.* A page can ask for a target of zero
  (`jitterBufferTarget`: Chrome 124, Firefox 115, Safari 27, by MDN's data).
  Transitive Robotics measured about 10 ms in that buffer on a remote link, on
  their setup (<https://transitiverobotics.com/blog/webrtc-latency-breakdown/>).

And WebRTC has two things we lack:

- **More networks.** A browser's WebTransport only dials out, so a robot behind
  a port-restricted or symmetric router is unreachable without a port mapping
  (SPEC.md, "Reachability"). With ICE both ends probe, and TURN is a standard
  relay that can run over UDP. Ours runs over TCP (ADR 0010).
- **More browsers.** Every current one, iPhone included.

The owner's position (2026-12-30): a transport of our own has no value in
itself. If WebRTC compares well, use it. What we make must be open source.

## Decision (proposed)

1. **WebRTC becomes a second direct transport, in the robot and in the browser
   SDK.** QUIC stays. Which one is tried first is decided by step 1.
2. **Video travels as a normal WebRTC video track**, with the browser's own
   loss handling, buffer and decoder. The publisher's H.264 is packetised and
   never re-encoded. Repair data, reassembly and pacing of our own are not used
   on this path.
3. **Control and messages travel on data channels.** The control stream and
   each `every` message use a reliable channel, and small `latest` messages an
   unordered one without resending, with the framing of ADR 0013.
4. **What sits above the transport is shared**: channels, roles, sessions,
   message rules, status, and the host APIs in C, Python, Rust and TOML. An
   integrator's code does not change with the transport.
5. **The robot still decides who gets in** (ADR 0012). It answers an offer only
   for a session its cloud announced, and sends no video and accepts no command
   before `hello` carries a token it has verified itself.
6. **Recovery uses what publishers already implement.** A browser's request for
   a keyframe becomes a `recovery-request`. The bandwidth estimate becomes an
   input to `seyd-qos`, whose targets still reach the publisher as
   `video-config`.
7. **The library is `str0m`** (MIT or Apache-2.0, 0.26 in November 2026). It does
   no I/O, so it can use the UDP socket the agent already binds and probes from.
   It implements ICE, encryption, H.264 packetisation, resending, bandwidth
   estimation and data channels. Its authors say its peer-to-peer use is less
   tested than its server use, which step 1 has to check.
8. **TURN is optional and standard.** Only the browser needs it: a robot can
   reach the relay's public address by itself. An open-source server such as
   coturn serves it, so self-hosting stays possible. A session through it is
   shown as relayed, as in ADR 0010.

### Why not only data channels

Carrying our existing format on unreliable data channels fits the current
interface with fewer changes and would also bring ICE and more browsers. But it
keeps all of our own video handling, which is the part in question, and puts a
second congestion control under it. It is the fallback if step 1 shows that our
video handling is clearly better and only the reach is missing.

## What it costs

- Two transports to test for every change. If one wins on every row in step 1,
  the other is removed later rather than kept out of habit.
- `Session` in `seyd-transport` hides QUIC and the relay behind datagrams and
  streams. A video track takes whole frames, so the engine's sender needs a
  second way out, above the packer.
- The browser SDK renders from a decoder it owns. With a track, the browser
  decodes. `emitFrames`, the canvas and the per-frame statistics need a second
  source or have to say that they are not available.
- Simulcast switching (ADR 0008) becomes a switch of source on one track, at a
  keyframe. Intra refresh without keyframes (ADR 0009) has to be tested: a
  browser may refuse to start without one.
- Signaling carries an offer, an answer and addresses between pilot and robot.
  That is an addition to signal v2 on both ends and in the cloud.
- H.265 and MJPEG stay on QUIC, unless the browser in question takes them.

## Build order

1. **Measure before building.** A test robot sends the same encoded frames over
   Seyd as it is today and over `str0m`, to the same browser. Each frame carries
   its capture time in the picture, read back from what the page shows, so both
   are measured the same way. Loss of 0, 1 and 5 %, single and in bursts, at
   round trips of 20, 80 and 150 ms, and a link that narrows. Reported: delay at
   the median and the 95th percentile, time frozen, frames shown.
2. **Decide with the owner**, on this rule set in advance:
   - WebRTC within 20 ms and frozen no longer: make it the default. Our own
     video handling gets no more work.
   - Ours halves the frozen time at equal delay on lossy links: keep it first,
     and WebRTC for the networks and browsers it cannot reach.
   - In between: WebRTC first where only it connects, QUIC elsewhere.
3. The robot side: offer and answer, ICE on the shared socket, the video track,
   data channels, admission.
4. The browser side, and `transport` as a setting on both ends.
5. TURN, and the measurements on real mobile networks.

Each step brings the documentation and the integration skill for what it exposes.
