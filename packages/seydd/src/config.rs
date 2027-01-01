// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! `seydd.toml` — see docs/protocol/seydd.md.

use serde::Deserialize;
use seyd_core::Delivery;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub agent: Agent,
    #[serde(default, rename = "channel")]
    pub channels: Vec<Channel>,
    #[serde(default)]
    pub publisher_control: Option<PublisherControl>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Agent {
    /// The robot's id as enrolled with the cloud; what pilots and the console see.
    pub robot_id: String,
    /// The signal server's WebSocket URL, `wss://host/ws`. Enrolment derives
    /// its REST address from it.
    pub signal_url: String,
    /// Ed25519 seed file, created on first run. The private half never leaves
    /// the robot; enrolment registers the public half (ADR 0007).
    #[serde(default = "default_credential_path")]
    pub credential_path: PathBuf,
    /// UDP port the QUIC endpoint binds; the port a router forward or pinhole
    /// must open.
    #[serde(default = "default_quic_port")]
    pub quic_port: u16,
    /// Bind and advertise IPv6 as well as IPv4.
    #[serde(default = "yes")]
    pub ipv6: bool,
    /// Ask the router for a port mapping (PCP, NAT-PMP, UPnP) during discovery,
    /// so a robot behind a consumer router is reachable without a manual forward.
    #[serde(default = "yes")]
    pub port_mapping: bool,
    /// The QoS ceiling: `latency`, `balanced` or `quality`.
    #[serde(default = "default_profile")]
    pub qos_profile: String,
    /// Concurrent pilot sessions (one driver, the rest observers).
    #[serde(default = "default_max_sessions")]
    pub max_sessions: u32,
    /// Skip discovery and advertise this host only (LAN testing).
    #[serde(default)]
    pub host_override: Option<String>,
    /// Ask for the cheapest useful recovery point (LTR → intra-refresh → IDR)
    /// rather than always demanding a keyframe. Set false for a publisher that
    /// mishandles any `kind` but `idr`.
    #[serde(default = "yes")]
    pub recovery_ladder: bool,
    /// Serve a session through the cloud relay when the pilot could not
    /// connect directly (ADR 0010). The pilot only asks after its direct
    /// attempts fail, and its HUD says so; set false to refuse relayed
    /// sessions altogether.
    #[serde(default = "yes")]
    pub relay: bool,
    /// Answer pilots that ask for the session over WebRTC (ADR 0014): those
    /// whose browser or network cannot use QUIC, and those set to prefer it.
    /// Needs H.264 on the first video channel. Each such session takes a UDP
    /// port of its own; set false on a robot whose firewall names its ports.
    #[serde(default = "yes")]
    pub webrtc: bool,
    /// Which one pilots try first: WebRTC (`true`) or QUIC (`false`), with the
    /// other as the fallback. Left out, it is WebRTC, which works in every
    /// browser, unless the robot has several video channels: WebRTC carries
    /// only the first. Set `false` to tune for the lowest delay.
    #[serde(default)]
    pub prefer_webrtc: Option<bool>,
    /// Admit pilots that present no session token (ADR 0012). Only for a local
    /// development cloud, which accepts pilots without one: anyone it lets
    /// through may then watch or drive this robot.
    /// `SEYD_ALLOW_ANONYMOUS_PILOTS=1` in the environment does the same.
    #[serde(default)]
    pub allow_anonymous_pilots: bool,
    /// How much of the bitrate messages may use beside video, in percent, 1 to
    /// 100. Counts messages on `every` channels and those over about 1 kB. The
    /// video is asked for that much less while they are being sent. Never less
    /// than 100 kbps; a robot without a video channel gives messages it all.
    #[serde(default = "default_message_share")]
    pub message_share: u32,
    /// One-time enrolment token, redeemed on first start when no credential
    /// exists yet. `SEYD_ENROLMENT_TOKEN` overrides it — prefer the
    /// environment, so a provisioning secret need not be written to disk.
    #[serde(default)]
    pub enrolment_token: Option<String>,
}

impl Agent {
    /// The enrolment token to use, environment first.
    pub fn enrolment_token(&self) -> Option<String> {
        std::env::var("SEYD_ENROLMENT_TOKEN")
            .ok()
            .filter(|t| !t.is_empty())
            .or_else(|| self.enrolment_token.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChannelKind {
    Video,
    Sensor,
    Command,
}

/// One simulcast layer of a video channel: the same picture, encoded again at a
/// different operating point (ADR 0008). Declared as `[[channel.layer]]`.
///
/// ```toml
/// [[channel]]
/// kind  = "video"
/// name  = "main"
/// codec = "avc1.42001f"   # must admit the *highest* layer
/// fps   = 25
///
///   [[channel.layer]]
///   name  = "low"
///   input = "rtsp://cam:554/Streaming/Channels/102"
///
///   [[channel.layer]]
///   name  = "high"
///   input = "rtsp://cam:554/Streaming/Channels/101"
///   activate_above_kbps = 1800
/// ```
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    /// The layer's name, reported in `layer` messages and the HUD.
    pub name: String,
    /// The stream carrying this encoding, `rtsp://` or `rtp://`.
    pub input: String,
    /// The ABR target at or above which this layer is the right choice. The
    /// lowest layer is the base and is used whenever nothing better is
    /// affordable, so leaving it at 0 is correct.
    #[serde(default)]
    pub activate_above_kbps: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Channel {
    /// `video`, `sensor` or `command`.
    pub kind: ChannelKind,
    /// The channel's name as shown to the pilot and used in `SeydSession.send`.
    pub name: String,
    #[serde(default)]
    /// Where the bytes come from: `rtsp://` or `rtp://` for video, `udp://` or
    /// `tcp://` for a sensor. The daemon listens on a sensor's address. Over UDP
    /// a datagram is a message; over TCP each message is preceded by its length
    /// as 4 bytes, most significant first. Required for `video` and `sensor` channels without layers.
    pub input: Option<String>,
    #[serde(default)]
    /// Where a `command` channel delivers each driver message. `udp://`: one
    /// datagram per message. `tcp://`: the daemon connects to that address, and
    /// again when the connection ends, and each message is preceded by its
    /// length as 4 bytes, most significant first.
    pub output: Option<String>,
    #[serde(default = "default_codec")]
    /// A WebCodecs codec string for video (`avc1.42001f`, `hev1.…`, `mjpeg`);
    /// `json` or `octet-stream` for messages.
    pub codec: String,
    #[serde(default)]
    /// Nominal frame rate of a video channel; 0 for messages.
    pub fps: u32,
    /// Simulcast layers. Empty means the single `input` above — the ordinary
    /// case, and what every pre-simulcast config keeps doing.
    #[serde(default, rename = "layer")]
    pub layers: Vec<Layer>,
    /// The most this video channel's publisher can encode, in kbps; 0 (the
    /// default) means it has no limit of its own. Set it when the encoder
    /// tops out below the QoS profile's ceiling — a drone whose highest
    /// setting is 4 Mbps under the `quality` profile's 6 — so the rate
    /// controller's range, floor and `video-config` requests stay within
    /// what the publisher can deliver.
    #[serde(default)]
    pub max_bitrate_kbps: u32,
    /// How a `sensor` or `command` channel delivers its messages. `latest`
    /// (the default): the newest counts and a lost one is not sent again, for
    /// joysticks and positions. `every`: each one arrives, in order, while the
    /// session lives, for mode switches and log lines. Never use `every` for
    /// motion.
    #[serde(default)]
    pub delivery: Delivery,
    /// The largest message a `sensor` or `command` channel carries, in bytes;
    /// larger ones are refused. 0 (the default) means 65507 over `udp://`, which
    /// is also the most a datagram holds, and 1048576 (1 MiB) over `tcp://`,
    /// where it can be at most 16777216 (16 MiB).
    #[serde(default)]
    pub max_message_bytes: u32,
    /// Keep the last message of a `sensor` channel and give it to each pilot who
    /// joins. For a map or a configuration that is published once.
    #[serde(default)]
    pub retain: bool,
    /// Drop a driver message on a `command` channel that is more than this many
    /// milliseconds old when it arrives, and report it as a `message-gap` with
    /// reason `too-old`. 0 never drops. Not set, it is 2000 on an `every`
    /// channel, and nothing is dropped on a `latest` one.
    #[serde(default)]
    pub max_age_ms: Option<u32>,
    /// The longest a `sensor` or `command` channel may go without a message, in
    /// milliseconds; 0 (the default) is no limit. When it passes, and again when
    /// messages are back, it is reported once: for commands as `silence` on the
    /// publisher-control port, from the first command on, and for sensors in the
    /// operator's page. Set it to several times the interval between messages.
    #[serde(default)]
    pub deadline_ms: u32,
    /// What the daemon sends to a `command` channel's `output` when `deadline_ms`
    /// passes without a command, as if the driver had sent it: the message that
    /// makes your robot stop, such as `{"stop":true}`.
    #[serde(default)]
    pub on_silence: Option<String>,
}

fn default_message_share() -> u32 {
    seyd_core::agent::DEFAULT_MESSAGE_SHARE
}

/// The most payload one UDP datagram over IPv4 can hold.
pub const MAX_UDP_MESSAGE: u32 = 65_507;

/// How messages cross between the daemon and the robot's own programs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    Udp(String),
    Tcp(String),
}

impl Endpoint {
    pub(crate) fn parse(url: &str) -> anyhow::Result<Self> {
        let u = url::Url::parse(url).map_err(|e| anyhow::anyhow!("{url:?}: {e}"))?;
        let port = u
            .port()
            .ok_or_else(|| anyhow::anyhow!("{url:?}: port required"))?;
        let addr = format!("{}:{port}", u.host_str().unwrap_or("127.0.0.1"));
        match u.scheme() {
            "udp" => Ok(Endpoint::Udp(addr)),
            "tcp" => Ok(Endpoint::Tcp(addr)),
            _ => anyhow::bail!("expected a udp:// or tcp:// url, got {url:?}"),
        }
    }
}

impl Channel {
    /// The `input` of a sensor or the `output` of a command channel.
    pub fn endpoint(&self) -> anyhow::Result<Endpoint> {
        let url = match self.kind {
            ChannelKind::Command => self.output.as_deref(),
            _ => self.input.as_deref(),
        };
        Endpoint::parse(url.unwrap_or_default())
            .map_err(|e| anyhow::anyhow!("channel {:?}: {e}", self.name))
    }

    /// `max_message_bytes` with the default for the channel's endpoint, so that
    /// a pilot refuses a command the output could not pass on. 0 for video.
    pub fn message_limit(&self) -> u32 {
        match (self.max_message_bytes, self.endpoint()) {
            _ if self.kind == ChannelKind::Video => 0,
            (0, Ok(Endpoint::Tcp(_))) => seyd_core::channels::DEFAULT_MAX_MESSAGE_BYTES,
            (0, _) => MAX_UDP_MESSAGE,
            (n, _) => n,
        }
    }

    /// The channel's inputs as `(layer_id, url)`, lowest layer first. A
    /// single-`input` channel yields exactly one, at layer 0, so callers need no
    /// special case.
    pub fn inputs(&self) -> Vec<(u8, String)> {
        if self.layers.is_empty() {
            return self.input.iter().map(|u| (0u8, u.clone())).collect();
        }
        let mut ls: Vec<&Layer> = self.layers.iter().collect();
        ls.sort_by_key(|l| l.activate_above_kbps);
        ls.iter()
            .enumerate()
            .map(|(i, l)| (i as u8, l.input.clone()))
            .collect()
    }

    /// The channel's layers as the core declares them, lowest first.
    pub fn layer_specs(&self) -> Vec<seyd_qos::simulcast::VideoLayer> {
        let mut ls: Vec<&Layer> = self.layers.iter().collect();
        ls.sort_by_key(|l| l.activate_above_kbps);
        ls.iter()
            .enumerate()
            .map(|(i, l)| seyd_qos::simulcast::VideoLayer {
                id: i as u8,
                name: l.name.clone(),
                activate_above_kbps: l.activate_above_kbps,
            })
            .collect()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct PublisherControl {
    /// `host:port` the daemon sends its JSON control messages to, one per datagram.
    pub udp: String,
}

fn default_credential_path() -> PathBuf {
    PathBuf::from("/var/lib/seyd/robot.key")
}
fn default_quic_port() -> u16 {
    4433
}
fn yes() -> bool {
    true
}
fn default_profile() -> String {
    "balanced".into()
}
fn default_max_sessions() -> u32 {
    4
}
fn default_codec() -> String {
    "json".into()
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
        let cfg: Config = toml::from_str(&text)?;
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> anyhow::Result<()> {
        if self.channels.len() > 255 {
            anyhow::bail!("at most 255 channels");
        }
        if seyd_qos::get(&self.agent.qos_profile).is_none() {
            anyhow::bail!("unknown qos_profile {:?}", self.agent.qos_profile);
        }
        if !(1..=100).contains(&self.agent.message_share) {
            anyhow::bail!("message_share is a percentage, 1 to 100");
        }
        for c in &self.channels {
            if c.kind == ChannelKind::Video
                && (c.delivery != Delivery::default() || c.max_message_bytes != 0)
            {
                anyhow::bail!(
                    "channel {:?}: `delivery` and `max_message_bytes` are for sensor and \
                     command channels; video has its own delivery",
                    c.name
                );
            }
            if c.retain && c.kind != ChannelKind::Sensor {
                anyhow::bail!(
                    "channel {:?}: `retain` is for sensor channels; a command is never \
                     repeated to the robot",
                    c.name
                );
            }
            if c.deadline_ms != 0 && c.kind == ChannelKind::Video {
                anyhow::bail!(
                    "channel {:?}: `deadline_ms` is for sensor and command channels",
                    c.name
                );
            }
            if c.on_silence.is_some() && (c.kind != ChannelKind::Command || c.deadline_ms == 0) {
                anyhow::bail!(
                    "channel {:?}: `on_silence` is for command channels with a `deadline_ms`",
                    c.name
                );
            }
            if c.max_age_ms.is_some() && c.kind != ChannelKind::Command {
                anyhow::bail!("channel {:?}: `max_age_ms` is for command channels", c.name);
            }
            if !c.layers.is_empty() {
                if c.kind != ChannelKind::Video {
                    anyhow::bail!(
                        "channel {:?}: [[channel.layer]] is for video channels only — \
                         simulcast selects between encodings of the same picture",
                        c.name
                    );
                }
                if c.input.is_some() {
                    anyhow::bail!(
                        "channel {:?}: has both `input` and [[channel.layer]]. Give the \
                         single stream as `input`, or every stream as a layer — not both",
                        c.name
                    );
                }
                if c.layers.len() > u8::MAX as usize {
                    anyhow::bail!("channel {:?}: at most 255 layers", c.name);
                }
                let mut seen = std::collections::HashSet::new();
                for l in &c.layers {
                    if !seen.insert(&l.name) {
                        anyhow::bail!(
                            "channel {:?}: two layers named {:?}; names identify them in \
                             logs and the pilot HUD, so they must differ",
                            c.name,
                            l.name
                        );
                    }
                }
                // Two layers that activate at the same target can never both be
                // chosen, which is a config bug that would otherwise present as
                // a rung that is silently never used.
                let mut points: Vec<u32> = c.layers.iter().map(|l| l.activate_above_kbps).collect();
                points.sort_unstable();
                if points.windows(2).any(|w| w[0] == w[1]) {
                    anyhow::bail!(
                        "channel {:?}: two layers share an `activate_above_kbps`; one of \
                         them could never be selected",
                        c.name
                    );
                }
                if points[0] != 0 {
                    anyhow::bail!(
                        "channel {:?}: the lowest layer must have `activate_above_kbps = 0` \
                         (it is the base, used when nothing better is affordable); the \
                         lowest here is {}",
                        c.name,
                        points[0]
                    );
                }
                continue;
            }
            match c.kind {
                ChannelKind::Video if c.input.is_none() => anyhow::bail!(
                    "channel {:?}: video needs `input`, or [[channel.layer]] entries for \
                     simulcast",
                    c.name
                ),
                ChannelKind::Sensor if c.input.is_none() => {
                    anyhow::bail!("channel {:?}: {:?} needs `input`", c.name, c.kind)
                }
                ChannelKind::Command if c.output.is_none() => {
                    anyhow::bail!("channel {:?}: command needs `output`", c.name)
                }
                ChannelKind::Video => {}
                ChannelKind::Sensor | ChannelKind::Command => {
                    let (most, why) = match c.endpoint()? {
                        Endpoint::Udp(_) => (
                            MAX_UDP_MESSAGE,
                            "the most a UDP datagram holds; use tcp:// for more",
                        ),
                        Endpoint::Tcp(_) => {
                            (seyd_core::channels::LARGEST_MAX_MESSAGE_BYTES, "16 MiB")
                        }
                    };
                    if c.max_message_bytes > most {
                        anyhow::bail!(
                            "channel {:?}: `max_message_bytes` can be at most {most}, {why}",
                            c.name
                        );
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MESSAGES: &str = include_str!("../../../examples/messages-robot/seydd.toml");

    #[test]
    fn the_messages_example_declares_both_kinds_of_delivery() {
        let cfg: Config = toml::from_str(MESSAGES).unwrap();
        cfg.validate().unwrap();
        let got: Vec<_> = cfg.channels.iter().map(|c| c.delivery).collect();
        use Delivery::{Every, Latest};
        assert_eq!(got, [Latest, Every, Latest, Latest, Every]);
        let limits: Vec<_> = cfg.channels.iter().map(|c| c.message_limit()).collect();
        assert_eq!(limits, [65_507, 65_507, 1 << 20, 65_507, 4096]);
        assert!(cfg.channels[2].retain);
        let tcp = |a: &str| Endpoint::Tcp(a.into());
        assert_eq!(cfg.channels[2].endpoint().unwrap(), tcp("127.0.0.1:5005"));
        assert_eq!(cfg.channels[4].endpoint().unwrap(), tcp("127.0.0.1:5011"));
    }

    #[test]
    fn delivery_settings_that_cannot_work_are_refused() {
        let refused = |from: &str, to: &str| {
            let cfg: Config = toml::from_str(&MESSAGES.replacen(from, to, 1)).unwrap();
            cfg.validate().unwrap_err().to_string()
        };
        assert!(refused("= 4096", "= 16777217").contains("16777216"));
        let udp = "max_message_bytes = 65508\ninput = \"udp://127.0.0.1:5002\"";
        assert!(refused("input = \"udp://127.0.0.1:5002\"", udp).contains("65507"));
        assert!(refused("udp://127.0.0.1:5002", "http://127.0.0.1:5002").contains("tcp://"));
        assert!(refused("udp://127.0.0.1:5002", "udp://127.0.0.1").contains("port"));
        let command = |line| format!("kind        = \"command\"\n{line}");
        assert!(refused("kind        = \"command\"", &command("retain = true")).contains("retain"));
        assert!(refused("retain = true", "max_age_ms = 5").contains("max_age_ms"));
        assert!(refused("deadline_ms = 500", "deadline_ms = 0").contains("on_silence"));
        let video = "kind = \"video\"";
        assert!(refused("kind  = \"sensor\"", video).contains("deadline_ms"));
        assert!(refused("[agent]", "[agent]\nmessage_share = 0").contains("message_share"));
        let video = "kind = \"video\"\ndelivery = \"every\"";
        assert!(refused("kind  = \"sensor\"", video).contains("video"));
        assert!(toml::from_str::<Config>(&MESSAGES.replace("\"every\"", "\"some\"")).is_err());
    }

    #[test]
    fn parses_reference_config() {
        let cfg: Config = toml::from_str(
            r#"
[agent]
robot_id = "seyd-demo"
signal_url = "ws://localhost:8080/ws"

[[channel]]
kind = "video"
name = "main"
input = "rtsp://cam/x"
codec = "avc1.42001f"
fps = 25

[[channel]]
kind = "command"
name = "ptz"
output = "udp://127.0.0.1:5004"

[publisher_control]
udp = "127.0.0.1:5003"
"#,
        )
        .unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.agent.quic_port, 4433);
        assert_eq!(cfg.channels[0].kind, ChannelKind::Video);
        assert_eq!(cfg.channels[1].codec, "json");
        // A single-input channel is layer 0 and nothing else.
        assert_eq!(
            cfg.channels[0].inputs(),
            vec![(0, "rtsp://cam/x".to_string())]
        );
        assert!(cfg.channels[0].layer_specs().is_empty());
    }

    fn simulcast_cfg(layers: &str) -> Config {
        toml::from_str(&format!(
            r#"
[agent]
robot_id = "seyd-demo"
signal_url = "ws://localhost:8080/ws"

[[channel]]
kind = "video"
name = "main"
codec = "avc1.420028"
fps = 25
{layers}
"#
        ))
        .unwrap()
    }

    const LADDER: &str = r#"
  [[channel.layer]]
  name = "high"
  input = "rtsp://cam/101"
  activate_above_kbps = 1800

  [[channel.layer]]
  name = "low"
  input = "rtsp://cam/102"
"#;

    #[test]
    fn layers_are_ordered_lowest_first_whatever_the_file_says() {
        // Declaration order must not decide layer ids: the ladder is defined by
        // the bitrate each rung needs.
        let cfg = simulcast_cfg(LADDER);
        cfg.validate().unwrap();
        let c = &cfg.channels[0];
        assert_eq!(
            c.inputs(),
            vec![
                (0, "rtsp://cam/102".to_string()),
                (1, "rtsp://cam/101".to_string())
            ]
        );
        let specs = c.layer_specs();
        assert_eq!((specs[0].id, specs[0].name.as_str()), (0, "low"));
        assert_eq!((specs[1].id, specs[1].activate_above_kbps), (1, 1800));
    }

    #[test]
    fn input_and_layers_together_is_refused() {
        let cfg = simulcast_cfg(&format!("input = \"rtsp://cam/x\"\n{LADDER}"));
        let e = cfg.validate().unwrap_err().to_string();
        assert!(e.contains("not both"), "{e}");
    }

    #[test]
    fn a_ladder_without_a_base_layer_is_refused() {
        // Every rung gated behind a bitrate means a bad link gets no video at
        // all, which would present as a dead channel rather than a config error.
        let cfg = simulcast_cfg(
            r#"
  [[channel.layer]]
  name = "low"
  input = "rtsp://cam/102"
  activate_above_kbps = 500

  [[channel.layer]]
  name = "high"
  input = "rtsp://cam/101"
  activate_above_kbps = 1800
"#,
        );
        let e = cfg.validate().unwrap_err().to_string();
        assert!(e.contains("activate_above_kbps = 0"), "{e}");
    }

    #[test]
    fn layers_that_can_never_both_be_chosen_are_refused() {
        let cfg = simulcast_cfg(
            r#"
  [[channel.layer]]
  name = "a"
  input = "rtsp://cam/102"

  [[channel.layer]]
  name = "b"
  input = "rtsp://cam/101"
"#,
        );
        let e = cfg.validate().unwrap_err().to_string();
        assert!(e.contains("could never be selected"), "{e}");
    }

    #[test]
    fn layers_on_a_command_channel_are_refused() {
        let cfg: Config = toml::from_str(
            r#"
[agent]
robot_id = "r"
signal_url = "ws://localhost:8080/ws"

[[channel]]
kind = "command"
name = "ptz"
output = "udp://127.0.0.1:5004"

  [[channel.layer]]
  name = "low"
  input = "rtsp://cam/102"
"#,
        )
        .unwrap();
        let e = cfg.validate().unwrap_err().to_string();
        assert!(e.contains("video channels only"), "{e}");
    }

    #[test]
    fn a_video_channel_with_neither_input_nor_layers_says_both_options() {
        let cfg = simulcast_cfg("");
        let e = cfg.validate().unwrap_err().to_string();
        assert!(e.contains("input") && e.contains("channel.layer"), "{e}");
    }
}
