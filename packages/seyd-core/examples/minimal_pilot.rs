// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! The smallest program on the operator's side (ADR 0019): print what a robot
//! sends, and send it a command ten times a second.
//!
//!     cargo run -p seyd-core --example minimal_pilot -- <robot_id> wss://…/ws [command-channel]
//!
//! For a robot that is not open to the public, put an API key with the
//! `session.create` scope in SEYD_API_KEY.

use seyd_core::channels::ChannelKind;
use seyd_core::{Pilot, PilotConfig, PilotEvent};
use std::time::Duration;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(robot_id), Some(signal_url)) = (args.next(), args.next()) else {
        anyhow::bail!("usage: minimal_pilot <robot_id> <signal_url> [command-channel]");
    };
    let drive = args.next();
    let (pilot, mut events) = Pilot::start(PilotConfig {
        robot_id,
        signal_url,
        api_key: std::env::var("SEYD_API_KEY").ok(),
        ..PilotConfig::default()
    });
    let mut command_channel = None;
    let mut every = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            e = events.recv() => match e {
                // `relayed` holds the reason when the cloud carries the session: show it.
                Some(PilotEvent::Connected { role, path_label, relayed, channels }) => {
                    println!("connected as {} over {path_label}, relayed: {relayed:?}", role.as_str());
                    command_channel = channels
                        .iter()
                        .find(|c| c.kind == ChannelKind::Command && Some(&c.name) == drive.as_ref())
                        .map(|c| c.id);
                }
                // An encoded picture, for a decoder of yours.
                Some(PilotEvent::Frame { channel, frame }) => {
                    println!("channel {channel}: {} bytes, keyframe: {}", frame.data.len(), frame.keyframe);
                }
                Some(e) => println!("{e:?}"),
                None => return Ok(()), // the robot ended it, or `stop` was called
            },
            _ = every.tick() => if let Some(id) = command_channel {
                // Repeated, so that the robot notices when it stops (ADR 0018).
                if let Err(e) = pilot.send(id, r#"{"throttle":0}"#.into()) {
                    eprintln!("not sent: {e}");
                }
            },
            _ = tokio::signal::ctrl_c() => pilot.stop(),
        }
    }
}
