# ADR 0014 — WebRTC as a second direct transport

**Status:** accepted 2026-12-30. The owner keeps both transports: QUIC first,
WebRTC where QUIC does not connect, and either one on request. Steps 1 to 4 are
built. A flight with a real drone over each, in the week of 2027-01-04, decides
whether the order stays.
**Amended 2026-12-31:** a robot can ask for WebRTC first (at the end).
**Changed 2027-01-01:** WebRTC is the standard, and QUIC the expert setting (at the
end). Built for robots with one camera.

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

## Decision

1. **WebRTC becomes a second direct transport, in the robot and in the browser
   SDK.** QUIC stays and is tried first. The setting `transport` picks one.
2. **Video travels as a normal WebRTC video track**, with the browser's own
   loss handling, buffer and decoder. The publisher's H.264 is packetised and
   never re-encoded. Repair data, reassembly and pacing of our own are not used
   on this path.
3. **Control and messages travel on three data channels**, which the browser
   opens: `datagrams` (unordered, never resent), `control` and `streams` (both
   reliable). They carry what the relay carries (ADR 0010, ADR 0013), so both
   ends use the relay's code for them.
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
   no I/O. Each session gets UDP sockets of its own, one per local address: the
   QUIC endpoint owns the agent's socket, and sharing it would mean sorting every
   packet in front of `quinn`.
   It implements ICE, encryption, H.264 packetisation, resending, bandwidth
   estimation and data channels. Its authors say its peer-to-peer use is less
   tested than its server use, which step 1 has to check.
8. **TURN is optional and standard.** Only the browser needs it: a robot can
   reach the relay's public address by itself. An open-source server such as
   coturn serves it, so self-hosting stays possible. A session through it is
   shown as relayed, as in ADR 0010. *Not built:* a page can name a TURN server
   today, but the session is then reported as direct.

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

1. **Measure before building.** *Done.* A test robot sends the same encoded frames over
   Seyd as it is today and over `str0m`, to the same browser. Each frame carries
   its capture time in the picture, read back from what the page shows, so both
   are measured the same way. Loss of 0, 1 and 5 %, single and in bursts, at
   round trips of 20, 80 and 150 ms, and a link that narrows. Reported: delay at
   the median and the 95th percentile, time frozen, frames shown.
2. **Decide with the owner.** *Done: in between, keep both.* The rule was set in
   advance:
   - WebRTC within 20 ms and frozen no longer: make it the default. Our own
     video handling gets no more work.
   - Ours halves the frozen time at equal delay on lossy links: keep it first,
     and WebRTC for the networks and browsers it cannot reach.
   - In between: WebRTC first where only it connects, QUIC elsewhere.
3. The robot side: offer and answer, ICE, the video track, data channels,
   admission. *Done.*
4. The browser side, and `transport` as a setting there; the robot has `webrtc`,
   on by default. *Done.*
5. TURN, and the measurements on real mobile networks.

Each step brings the documentation and the integration skill for what it exposes.

## As built

- **Only the first video channel**, and only as H.264. A robot whose first video
  channel is something else does not offer WebRTC. Pilots that need several
  cameras at once use QUIC.
- **The robot asks for 90 % of the estimated bandwidth**, and follows a falling
  estimate at once instead of at the next step of the rate control.
- **The bandwidth estimate starts with the first picture.** Nothing is sent while
  the pilot's token is checked, and the estimator took that silence for a slow
  link: video ran at half its rate for the first 15 s.
- **Pictures that wait in the sender are counted as backlog**, so whole pictures
  are dropped before they are sent, as on QUIC. The limit is half a second at the
  estimated rate rather than two pictures: WebRTC spreads a picture out on
  purpose, and the QUIC limit froze the start of a session for 1.5 to 2 s.
- **A silent pilot is let go after 10 s**, as on QUIC. ICE alone took 30 s.
- **`aws-lc-sys`, a C library, comes with it.** `str0m`'s pure-Rust crypto option
  still pulls it in for certificates. It needs a C compiler to build, as `ring`
  already did.
- **It performs as the test sender did.** Twelve seconds per run, two runs, no
  hold: at 80 ms it froze 0 s without loss, 1.3 and 1.5 s at 5 % scattered, 0.9
  and 0.8 s in bursts; at 2 Mbps 0.1 and 0 s.
- **The connection lives on the page's main thread**, because browsers offer
  `RTCPeerConnection` nowhere else. The engine stays in its worker and gets a
  `MessagePort` to it. Pictures come from `MediaStreamTrackProcessor` where it
  exists and otherwise from a hidden `<video>`, and are drawn on the same canvas.
- **No latency number of ours ("g2g").** It needs our frame header, which an
  ordinary track does not carry. The page shows the browser's buffer time and
  the round trip instead.
- **No holding by default.** `presentationDelayMs` becomes the browser's
  `jitterBufferTarget`, and unset means 0. The profile's hold does not apply.

## What step 1 showed (2026-12-30)

One Mac, headless Chrome, a moving 720p picture at 30 fps and 3 Mbps, encoded
live. Loss and delay were simulated, in both directions. Delay runs from "picture
ready to encode" to "first seen in the page": no camera and no screen. Frozen
time is what each gap between undamaged pictures has beyond 100 ms, in a window
of 15 s.

Each side ran in two settings. Seyd with the `balanced` profile, which holds a
frame 100 ms for even motion, and without holding. WebRTC with a jitter buffer
target of 0, and also with the sender asking Chrome to show each picture at once
(the `playout-delay` header extension).

Medians, as **typical delay / frozen time**:

| Round trip, loss | Runs | Seyd | Seyd, no hold | WebRTC | WebRTC, at once |
|---|---|---|---|---|---|
| 20 ms, none | 1 | 131 ms / 0 | 39 ms / 0 | 59 ms / 0 | 45 ms / 0 |
| 20 ms, 5 % scattered | 1 | 138 ms / 0 | 33 ms / 0 | 62 ms / 0.7 s | 46 ms / 1.6 s |
| 20 ms, 5 % in bursts | 1 | 133 ms / 1.9 s | 41 ms / 1.1 s | 70 ms / 1.0 s | 45 ms / 0.5 s |
| 80 ms, 1 % scattered | 4 | 161 ms / 0 | 68 ms / 0 | 106 ms / 0.1 s | 75 ms / 0.6 s |
| 80 ms, 5 % scattered | 4 | 160 ms / 0.1 s | 65 ms / 0.2 s | 110 ms / 2.0 s | 106 ms / 2.1 s |
| 80 ms, 5 % in bursts | 4 | 163 ms / 1.4 s | 67 ms / 1.9 s | 109 ms / 0.9 s | 76 ms / 1.9 s |
| 150 ms, 5 % scattered | 1 | 196 ms / 0.3 s | 99 ms / 0.3 s | 234 ms / 4.2 s | 238 ms / 3.8 s |
| 150 ms, 5 % in bursts | 4 | 194 ms / 2.4 s | 104 ms / 2.3 s | 157 ms / 3.6 s | 110 ms / 4.8 s |

A link of 2 Mbps for a 3 Mbps picture, 40 ms round trip, no added loss, 20 s:

| | Seyd | Seyd, no hold | WebRTC | WebRTC, at once |
|---|---|---|---|---|
| From 3 s in, 1 run: frozen | 3.3 s | 3.0 s | 0 | 0 |
| From 10 s in, 3 runs: frozen | 0, 1.2, 0 s | 0, 0.7, 0 s | 0, 0, 0 | 0, 0, 0 |
| From 10 s in: typical delay | 153 ms | 68 ms | 182 ms | 123 ms |
| From 10 s in: video sent | 1.3 Mbps | 1.2 Mbps | 1.9 Mbps | 1.9 Mbps |

**What it means**

- **Scattered loss: ours is clearly better**, and by more the longer the round
  trip. Repair data sent ahead costs no round trip.
- **Loss in bursts: no clear winner.** At 20 and 80 ms WebRTC froze as long or
  less. At 150 ms ours froze about half as long as WebRTC shown at once, at the
  same delay. We also showed some damaged pictures; WebRTC showed none. Our repair
  data follows directly after the packets it protects, so one burst takes both,
  and we never send a lost packet again.
- **A narrow link: WebRTC is better.** Our rate control moves in fixed steps once
  a second, without estimating the link. It freezes at the start and then uses
  about a third less of the link, at a lower delay.
- **Our 100 ms hold is the largest delay in the table.** Without it ours is a
  little faster than the fastest WebRTC setting, and here it seldom froze longer.
  The hold exists for even motion with a real camera (ADR 0005), which this
  test does not judge.

**What it does not show.** `str0m` sends no repair data; a WebRTC sender that
does would do better on scattered loss. The encoder answers every recovery
request with a keyframe. One machine, one browser, simulated links: no mobile
network, no Safari. Rows with one run are indications.

**Against the rule in step 2** this is the in-between case. WebRTC is not as good
on lossy links, and ours does not halve the frozen time when loss comes in bursts
on a short or medium link.

## Amendment, 2026-12-31: a robot can ask for WebRTC first

On an iPhone (Chrome, on Wi-Fi) the first live sessions connected over WebRTC, but
only after the QUIC attempt had used up its 10 s: the packets reached the robot and
the browser never finished the handshake. A robot whose visitors mostly come with
phones should not cost each of them that wait.

- **The robot says so**, with `prefer_webrtc` in its `announce`, passed on in the
  `offer`. It is off by default, and the general order stays: QUIC, WebRTC, relay.
  With it the order is WebRTC, QUIC, relay.
- **Not decided by the browser's name.** Whoever runs the robot knows its visitors;
  a list of browsers in the SDK would be out of date as soon as one of them is fixed.
- **A pilot that sets `transport` is not affected**, so the comparison flights are not.
- Rust and `seydd.toml`; C and Python take the default until PLAN.md item 33.

## Direction, 2027-01-01: WebRTC becomes the standard

The owner's position: the people we build for make robots and are not specialists in
streaming. WebRTC runs in every current browser without anything to set up, and that
is what they need first. Our own transport is for those who want to tune the delay
lower than WebRTC goes. So the order turns: **WebRTC, then QUIC, then the relay**,
for every robot, and `transport = quic` remains for the expert.

**The measurements above support it.** With the settings a newcomer gets, WebRTC was
quicker than ours in seven of eight rows, because our `balanced` profile holds each
picture 100 ms. Without the hold, ours was the quickest in every row, by 4 to 41 ms
at 20 and 80 ms round trip, and it froze less than WebRTC when loss was scattered. That is the
expert's case, and it has to be described with its price: uneven motion.

**Built for robots with at most one video channel:**

- `prefer_webrtc` is now *unset* by default, and unset means WebRTC first when nothing
  is lost by it. A robot with several video channels still asks for QUIC, since
  WebRTC carries only the first. `true` and `false` decide it by hand.
- No change to signaling: the robot sends the same field as before. Older pilots
  follow it, and a robot that does not send it is treated as before.
- WebRTC gets 6 s when QUIC can still be tried, instead of 12. Where it works it takes
  about a second.
- Made-up loss and chosen paths (`loss`, `paths`) exist on QUIC only. With either set,
  a pilot starts there.

Tested with one robot, `seydd` with x264 and intra refresh, no transport set anywhere:
Chrome and Firefox 162 on a Mac connected over WebRTC in 0.4 s and showed 30 pictures a
second. With every address removed from both descriptions, WebRTC failed and QUIC took
over after 6 s. Safari 26.6 connected and received messages and video packets, but its
window was hidden, where a browser draws nothing, so **its picture is unconfirmed**.

Left, before it holds for every robot: several cameras over WebRTC, a session through
TURN shown as relayed, and Safari.

The drone flight in the week of 2027-01-04 no longer decides which comes first. It
tells whether the expert setting is worth recommending.
