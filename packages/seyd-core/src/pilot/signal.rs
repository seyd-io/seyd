// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! The pilot's side of signaling (`docs/protocol/signal-v2.md`): a session
//! token, one WebSocket, and an offer to connect to.

use super::{PilotConfig, Scope};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

const PATIENCE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Candidate {
    pub(crate) url: String,
    pub(crate) label: String,
    #[serde(default)]
    pub(crate) priority: u32,
    #[serde(default)]
    pub(crate) needs_probe: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Relay {
    pub(crate) url: String,
    pub(crate) token: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Offer {
    pub(crate) session_id: String,
    #[serde(default)]
    pub(crate) candidates: Vec<Candidate>,
    #[serde(default)]
    pub(crate) cert_fingerprints: Vec<String>,
    #[serde(default)]
    pub(crate) p2p_hint: String,
    #[serde(default)]
    pub(crate) relay: Option<Relay>,
    /// Takes this session's place later, and with it the driver's.
    #[serde(default)]
    pub(crate) resume: Option<String>,
}

/// A session token: asked for with the API key, or with nothing for a robot
/// that is open to the public. `None` where the server gives none, which a
/// development server does not mind.
pub(crate) async fn token(cfg: &PilotConfig) -> anyhow::Result<Option<String>> {
    if let Some(t) = &cfg.token {
        return Ok(Some(t.clone()));
    }
    let base = cfg.signal_url.replacen("ws", "http", 1);
    let url = format!("{}/api/v1/session-tokens", base.trim_end_matches("/ws"));
    let client = reqwest::Client::builder().timeout(PATIENCE).build()?;
    let ask = |scope: Scope| {
        let body = json!({ "robot_id": cfg.robot_id, "scope": scope.as_str() });
        let mut r = client
            .post(&url)
            .header("content-type", "application/json")
            .body(body.to_string());
        if let Some(key) = &cfg.api_key {
            r = r.bearer_auth(key);
        }
        r.send()
    };
    let mut r = ask(cfg.scope).await?;
    if cfg.scope == Scope::Drive && matches!(r.status().as_u16(), 401 | 403) {
        // It may be open for watching only. The role says which it became.
        r = ask(Scope::Observe).await?;
    }
    let status = r.status();
    if !status.is_success() {
        anyhow::ensure!(cfg.api_key.is_none(), "the API key was refused: {status}");
        tracing::debug!(%status, "no session token");
        return Ok(None);
    }
    let v: Value = serde_json::from_slice(&r.bytes().await?)?;
    Ok(v["token"].as_str().map(str::to_owned))
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Dropping it ends the session at the robot, so it lives as long as the session.
pub(crate) struct Signal(Socket);

impl Signal {
    pub(crate) async fn open(url: &str, token: Option<&str>) -> anyhow::Result<Self> {
        let opening = async {
            let (ws, _) = tokio_tungstenite::connect_async(url).await?;
            let mut s = Signal(ws);
            s.send(json!({"type": "auth", "v": 2, "role": "pilot", "token": token}))
                .await?;
            s.expect("auth-ok").await?;
            Ok(s)
        };
        let opened = tokio::time::timeout(PATIENCE, opening).await;
        opened.map_err(|_| anyhow::anyhow!("the signal server does not answer"))?
    }

    pub(crate) async fn offer(
        &mut self,
        robot_id: &str,
        resume: Option<&str>,
    ) -> anyhow::Result<Offer> {
        self.send(json!({
            "type": "connect", "robot_id": robot_id, "resume": resume,
            "client": {"kind": "native", "alpn": "seyd/2"},
        }))
        .await?;
        let offer = tokio::time::timeout(PATIENCE, self.expect("offer")).await;
        let offer = offer.map_err(|_| anyhow::anyhow!("the signal server does not answer"))??;
        Ok(serde_json::from_value(offer)?)
    }

    pub(crate) async fn send(&mut self, v: Value) -> anyhow::Result<()> {
        Ok(self.0.send(Message::Text(v.to_string().into())).await?)
    }

    pub(crate) async fn ping(&mut self) {
        let _ = self.0.send(Message::Ping(Default::default())).await;
    }

    /// The next message, or `None` once the socket is gone.
    pub(crate) async fn next(&mut self) -> Option<Value> {
        loop {
            match self.0.next().await?.ok()? {
                Message::Text(t) => {
                    if let Ok(v) = serde_json::from_str(&t) {
                        return Some(v);
                    }
                }
                Message::Close(_) => return None,
                _ => {}
            }
        }
    }

    async fn expect(&mut self, kind: &str) -> anyhow::Result<Value> {
        while let Some(v) = self.next().await {
            match v["type"].as_str() {
                Some(t) if t == kind => return Ok(v),
                Some("denied") => {
                    anyhow::bail!("refused: {}", v["reason"].as_str().unwrap_or("?"))
                }
                Some("robot-offline") => anyhow::bail!("the robot is offline"),
                _ => {}
            }
        }
        anyhow::bail!("the signal server closed the connection")
    }
}
