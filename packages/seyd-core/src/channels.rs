// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChannelKind {
    Video,
    Sensor,
    Command,
}

/// How a sensor or command channel delivers its messages (ADR 0013). Video has
/// its own rules and ignores this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Delivery {
    /// The newest message is the one that matters: a lost one is not sent
    /// again and never delays the next. For joysticks, positions, scans.
    #[default]
    Latest,
    /// Each message arrives, once and in order, while the session lives. For
    /// mode switches, photo triggers, log lines. **Never for motion**: after a
    /// stall the commands would arrive late and all at once.
    Every,
}

/// The size limit of a message on a channel that sets none.
pub const DEFAULT_MAX_MESSAGE_BYTES: u32 = 1024 * 1024;

/// The largest `max_message_bytes` a channel may set.
pub const LARGEST_MAX_MESSAGE_BYTES: u32 = 16 * 1024 * 1024;

/// A declared channel; serialises to the `{id, kind, name, codec, fps,
/// delivery}` shape used by `welcome` and `announce`, plus `layers` where the publisher offers
/// more than one encoding of the same picture (ADR 0008).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelSpec {
    pub id: u8,
    pub kind: ChannelKind,
    pub name: String,
    /// WebCodecs identifier, carried to the pilot's decoder untouched. With
    /// simulcast it must admit the *highest* layer: the pilot configures once,
    /// and `avc1.42001f` is Baseline level 3.1, whose 3600-macroblock ceiling is
    /// exactly 1280x720.
    pub codec: String,
    #[serde(default)]
    pub fps: u32,
    /// Simulcast layers, lowest first. Empty or one-element means a single
    /// stream and no selection ever happens — the pre-simulcast behaviour.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<seyd_qos::simulcast::VideoLayer>,
    /// The most a video channel's publisher can encode, in kbps; 0 = no limit
    /// of its own. When it is below the QoS profile's ceiling, the rate
    /// controller's whole range — ceiling, floor, backlog budget and every
    /// `video-config` request — is scaled to it, so Seyd never asks for a
    /// bitrate the encoder cannot produce. Local to the agent: not announced.
    #[serde(default, skip_serializing)]
    pub max_bitrate_kbps: u32,
    /// Whether the newest message is enough or each one must arrive. Sensor
    /// and command channels only.
    #[serde(default)]
    pub delivery: Delivery,
    /// The largest message the channel carries, in bytes; 0 means
    /// [`DEFAULT_MAX_MESSAGE_BYTES`]. Larger ones are refused at the sender and
    /// by the receiver. Capped at [`LARGEST_MAX_MESSAGE_BYTES`].
    #[serde(default, skip_serializing_if = "is_zero")]
    pub max_message_bytes: u32,
    /// Sensor channels only: keep the last message and give it to each pilot
    /// who joins, for a map or a configuration published once. Messages on such
    /// a channel go on streams whatever their size, so that the last one always
    /// arrives. A pilot older than ADR 0013 is not given it on joining. A
    /// command is never kept.
    #[serde(default, skip_serializing_if = "is_false")]
    pub retain: bool,
    /// Command channels only: drop a command that is more than this many
    /// milliseconds old when it starts to arrive, and report it as
    /// [`GapReason::TooOld`](crate::GapReason::TooOld). `Some(0)` never drops;
    /// `None` means [`DEFAULT_EVERY_MAX_AGE_MS`] on an `every` channel and never
    /// on a `latest` one. Local to the agent: not announced.
    #[serde(default, skip_serializing)]
    pub max_age_ms: Option<u32>,
    /// The longest a sensor or command channel may go without a message, in
    /// milliseconds; 0 = no limit (ADR 0018). The receiving end reports it once
    /// when that passes and once when messages are back: for commands the robot,
    /// as [`AgentEvent::Silence`](crate::AgentEvent::Silence), from the first
    /// command on; for sensors the pilot.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub deadline_ms: u32,
}

/// How old a command on an `every` channel may be when it sets no
/// [`ChannelSpec::max_age_ms`].
pub const DEFAULT_EVERY_MAX_AGE_MS: u32 = 2_000;

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl ChannelSpec {
    /// The age limit in force for commands, or `None` for no limit.
    pub fn age_limit_ms(&self) -> Option<u32> {
        let default = match self.delivery {
            Delivery::Every => DEFAULT_EVERY_MAX_AGE_MS,
            Delivery::Latest => 0,
        };
        Some(self.max_age_ms.unwrap_or(default)).filter(|&ms| ms > 0)
    }

    /// The size limit in force, with the default and the cap applied.
    pub fn message_limit(&self) -> usize {
        match self.max_message_bytes {
            0 => DEFAULT_MAX_MESSAGE_BYTES as usize,
            n => n.min(LARGEST_MAX_MESSAGE_BYTES) as usize,
        }
    }
}
