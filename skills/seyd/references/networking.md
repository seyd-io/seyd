# Networking: the direct path and the relay

The pilot is a browser, so it is a QUIC client and nothing else: it only
opens outbound connections, and its network needs nothing beyond letting UDP
out. Reachability is one question: **can an unsolicited inbound UDP packet
reach the robot's QUIC port** (4433 by default)? Everything in the plan's
network section follows from the answer for the user's network.

## What the robot announces

At start and on every network change the agent gathers candidates:

| Label | Priority | Where it comes from |
|---|---|---|
| `host` | 240 | Each local IPv4 address. Works only from the robot's own LAN. |
| `portmap` | 220 | The router's external address and port when it granted a PCP, NAT-PMP or UPnP mapping (a 3600 s lease the agent renews) *and* that address is globally routable. A mapping to a private address (double NAT, CGNAT) is not advertised. |
| `host6` | 200 | Each global IPv6 address, when `ipv6 = true`. IPv6 removes the NAT, not the router's firewall. |
| `srflx` | 150 | The public address and port two STUN servers agreed on. Skipped behind a symmetric NAT. |

With them travels a `NatReport` (`ipv4.nat` cone / symmetric / unknown,
`ipv4.cgnat`, `ipv6`, `portmap` result, a `hint` of `likely` / `lan-only` /
`none`). On every announce the cloud's prober makes one real QUIC dial per
public candidate and folds the result in (`candidates[].ok`,
`ipv6.inbound_ok`), so the console shows the outlook
before any pilot tries. `seydd`'s startup log (`candidate …`, `nat_report`)
says the same on the robot.

## The race in the browser

The engine dials every candidate by priority: `host` and `portmap` at once,
`srflx` and `host6` after a 400 ms hold so the agent's probe packets toward
the pilot can open NAT state first. The first WebTransport session ready
wins and every other attempt is closed. Deadline from the hint: 10 s for
`likely`, 4 s `lan-only`, 2 s `none`. A race ends with one `FailureReason`:
`no-candidates`, `all-candidates-timeout`, `cert-mismatch`,
`handshake-timeout`; `robot-offline` and `token-rejected` come from
signalling before any race; `relay-unavailable` from the relay step.

A page on a public origin is refused a connection to a private address
unless the user allows Chrome's local-network-access prompt; a same-LAN
pilot then falls through `host` to a hairpin over `srflx` or `portmap`.

## WebRTC, the standard route

A robot with at most one video channel, in H.264, asks pilots to try WebRTC
first and QUIC second; nothing has to be set. While trying, `connecting` is the
state. Once connected, `pathLabel` becomes `webrtc`, `transport` stays `'p2p'`. Channels,
roles, commands and messages work the same. What differs, and what the plan
has to say:

- Only the first video channel is carried. Several cameras need QUIC,
  and such a robot asks for QUIC first by itself.
- `g2gP50Ms` is `null`; `PilotStats.webrtc` holds the browser's counters.
- Each session takes a random UDP port on the robot. A firewall that names
  ports needs `webrtc = false` in `seydd.toml` (`AgentConfig.webrtc` in Rust;
  not settable from C or Python), or UDP open.
- It passes some routers QUIC cannot (port-restricted), not two symmetric ones.
- A TURN server of the user's own can be named in `iceServers`; such a session
  is reported as direct.

`transport` (`auto`, `quic`, `webrtc`) on the session or element picks one.
Leave it at `auto` unless the plan says why not. `prefer_webrtc` in `seydd.toml`
(`AgentConfig.prefer_webrtc`, an `Option<bool>`, in Rust; C and Python take the
automatic choice) sets the order for every pilot of a robot. The fallback stays: 6 s
for WebRTC before QUIC is tried, up to 10 s the other way round.

**QUIC is the expert's choice** for the lowest delay: `transport: 'quic'` with
`presentationDelayMs: 0`, on Chrome or Edge, at the price of less even motion. Suggest it
only to a user who has driven with the standard route and wants quicker reactions.

**Operators on iPhones** need WebRTC: QUIC never connects there. A robot with several
cameras makes them wait 10 s first; set `prefer_webrtc = true` if they can do with one.

## The relay decision

Taken last and only when offered: after the direct attempts have failed, if the offer
carried a relay (the robot announced `relay = true` and the server has it
enabled) and the session allows it (`relay` option; `relay="0"` on the
element), the engine emits `relay` with the diagnosis and attaches to the
WebSocket relay on the signal server. No relay-first mode, no retry through
the relay, no live upgrade back: a relayed session stays relayed until it
ends, and reload retries the race. It is always shown: `transport:
'relay'`, the amber RELAY badge, the amber HUD path line, the guidance box.
It is metered, priced separately and adds a hop and a TCP leg; it drops on a
server deploy and at the hosted platform's 60-minute request cap (the pilot
re-races and re-relays). Treat it as a first-day fallback while the network
change below is made, never as the design.

## Check before enrolling

On a cellular or unfamiliar uplink, read the router's WAN address first. An
address in `100.64.0.0/10` (or any private range) on the WAN side means
carrier-grade NAT or double NAT: no port mapping can produce a direct path
from there, and the plan must include the SIM, APN or IPv6 change below
before any pilot tries. A globally routable WAN address plus UPnP or
NAT-PMP, or a manual forward of UDP 4433, is the ordinary case.

## What to change, by network (from the field runs)

- **Office or home network with an ordinary (cone) NAT**: works without
  configuration, by hole punch over `srflx`.
- **Consumer 4G/5G router**: not reachable out of the box on either address
  family (carrier NAT port-restricted; the router's stateful IPv6 firewall
  drops unsolicited inbound). **Enable UPnP or NAT-PMP on the router** and
  the agent installs the pinhole itself (`portmap`). Otherwise forward UDP
  4433 to the robot once, or use a SIM with a public IP.
- **Carrier-grade NAT** (`100.64.0.0/10` on the router's WAN side): no port
  mapping can help. Enable IPv6 on the SIM or APN, get a public-IP SIM, or
  put the robot behind a router on a non-CGNAT uplink. Starlink's standard
  plan is CGNAT; its IPv6 is the way out (`docs/starlink.md`).
- **Global IPv6 present**: open a pinhole for UDP 4433 in the router's IPv6
  firewall; the prober's `inbound_ok` says whether it worked.
- **Static public address or data centre**: forward or allow UDP 4433; the
  `srflx` or `portmap` candidate then answers the prober.
- **Pilot side**: only outbound UDP matters. A corporate network or VPN that
  blocks it is fixed by another network; a phone hotspot works.
- **Ports**: the robot needs outbound 443/TCP (signalling WebSocket) and
  inbound UDP on `quic_port`; the pilot needs outbound 443/TCP and outbound
  UDP.

## Failure classes shown to the operator

`<seyd-connect-error>` sorts a failure into one of: `robot-offline`,
`cert-or-token`, `pilot-udp-blocked`, `robot-cgnat`, `robot-symmetric-nat`,
`robot-port-restricted`, `robot-upstream-firewall`, `robot-ipv6-firewalled`,
`unknown`, and links each to its own page in the developer documentation's
Networking section (for example `/docs/networking/classes/robot-cgnat/`)
with the exact router or SIM change. When a user reports "it will not
connect", read the guidance box's Diagnostics (reason, candidates, NAT
report) or the console's robot page before changing anything.
