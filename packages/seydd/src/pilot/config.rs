// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! The configuration of `seydd pilot` (ADR 0019).

use crate::config::Endpoint;
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PilotFile {
    pub operator: Operator,
    #[serde(default, rename = "channel")]
    pub channels: Vec<LocalChannel>,
    #[serde(default)]
    pub status: Option<Status>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operator {
    /// The robot to connect to.
    pub robot_id: String,
    /// The signal server, the same as the robot's.
    pub signal_url: String,
    /// A file that holds an API key with the `session.create` scope, for a robot
    /// that is not open to the public. The environment variable `SEYD_API_KEY`
    /// does the same and wins.
    #[serde(default)]
    pub api_key_file: Option<PathBuf>,
    /// Take the driver's place when it is free. `false` only ever watches.
    #[serde(default = "yes")]
    pub drive: bool,
    /// Accept the cloud relay when no direct path connects (ADR 0010). It is
    /// slower, and the log and the status messages say when it is in use.
    #[serde(default = "yes")]
    pub relay: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalChannel {
    /// The channel's name at the robot. What kind it is, the robot says.
    pub name: String,
    /// Where what the robot sends goes. A video channel: `rtp://host:port`. A
    /// sensor channel: `udp://host:port`, one datagram per message, or
    /// `tcp://host:port`, where a program listens and gets each message after its
    /// length (u32, network byte order). The host may be another machine on this
    /// network or a multicast group.
    #[serde(default)]
    pub output: Option<String>,
    /// Where commands for the robot are taken in: `udp://host:port` or
    /// `tcp://host:port`, framed as for `output`. Use `127.0.0.1` unless another
    /// machine sends them: whoever can reach this port can drive the robot.
    #[serde(default)]
    pub input: Option<String>,
    /// Write a session description (SDP) of a video channel to this file, for
    /// programs that open one: `ffplay`, VLC, GStreamer.
    #[serde(default)]
    pub sdp: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    /// `host:port` that gets one JSON object per datagram when the connection
    /// comes, goes or is relayed, a sensor goes silent, or messages are lost.
    pub udp: String,
}

fn yes() -> bool {
    true
}

/// A local socket, by direction.
#[derive(Debug, Clone, PartialEq)]
pub enum Local {
    Video(String),
    Out(Endpoint),
    In(Endpoint),
}

impl LocalChannel {
    pub fn local(&self) -> anyhow::Result<Local> {
        let r = match (&self.output, &self.input) {
            (Some(o), None) => match o.strip_prefix("rtp://") {
                Some(addr) => Endpoint::parse(&format!("udp://{addr}")).map(|e| match e {
                    Endpoint::Udp(a) | Endpoint::Tcp(a) => Local::Video(a),
                }),
                None => Endpoint::parse(o).map(Local::Out),
            },
            (None, Some(i)) => Endpoint::parse(i).map(Local::In),
            _ => Err(anyhow::anyhow!("give it either an `output` or an `input`")),
        };
        let local = r.map_err(|e| anyhow::anyhow!("channel {:?}: {e}", self.name))?;
        anyhow::ensure!(
            self.sdp.is_none() || matches!(local, Local::Video(_)),
            "channel {:?}: `sdp` goes with an rtp:// output",
            self.name
        );
        Ok(local)
    }
}

impl PilotFile {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let cfg: PilotFile = toml::from_str(text)?;
        for (i, c) in cfg.channels.iter().enumerate() {
            c.local()?;
            anyhow::ensure!(
                cfg.channels[..i].iter().all(|o| o.name != c.name),
                "channel {:?} is listed twice",
                c.name
            );
        }
        Ok(cfg)
    }
}

impl Operator {
    pub fn api_key(&self) -> anyhow::Result<Option<String>> {
        let key = match (std::env::var("SEYD_API_KEY"), &self.api_key_file) {
            (Ok(k), _) => k,
            (_, Some(f)) => std::fs::read_to_string(f)
                .map_err(|e| anyhow::anyhow!("api_key_file {}: {e}", f.display()))?,
            _ => return Ok(None),
        };
        Ok(Some(key.trim().to_owned()).filter(|k| !k.is_empty()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_example_is_valid_and_mistakes_are_named() {
        let example = include_str!("../../../../examples/operator/operator.toml");
        let cfg = PilotFile::parse(example).unwrap();
        assert!(cfg.operator.drive && cfg.operator.relay && cfg.channels.len() >= 3);
        assert_eq!(
            cfg.channels[0].local().unwrap(),
            Local::Video("127.0.0.1:5600".into())
        );
        let head = "[operator]\nrobot_id = \"r\"\nsignal_url = \"ws://x/ws\"\n";
        for (rest, says) in [
            ("[[channel]]\nname = \"a\"", "either"),
            (
                "[[channel]]\nname = \"a\"\noutput = \"udp://h:1\"\ninput = \"udp://h:2\"",
                "either",
            ),
            ("[[channel]]\nname = \"a\"\noutput = \"rtp://h\"", "port"),
            (
                "[[channel]]\nname = \"a\"\noutput = \"udp://h:1\"\nsdp = \"x\"",
                "sdp",
            ),
            (
                "[[channel]]\nname = \"a\"\ninput = \"udp://h:1\"\n[[channel]]\nname = \"a\"\ninput = \"udp://h:2\"",
                "twice",
            ),
            ("[[channels]]\nname = \"a\"", "channels"),
        ] {
            let e = PilotFile::parse(&format!("{head}{rest}")).unwrap_err();
            assert!(e.to_string().contains(says), "{rest}: {e}");
        }
    }
}
