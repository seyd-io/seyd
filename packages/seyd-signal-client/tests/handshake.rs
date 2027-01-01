// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! Drives the client against an in-process fake signal server.

use base64::Engine;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use futures_util::{SinkExt, StreamExt};
use seyd_signal_client::{messages::*, Config, Event, Identity};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn authenticates_announces_and_receives_pilot_connecting() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let nonce = vec![7u8; 32];
    let nonce_b64 = base64::engine::general_purpose::STANDARD.encode(&nonce);

    let server = tokio::spawn({
        let nonce = nonce.clone();
        async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            ws.send(Message::Text(
                format!(r#"{{"type":"challenge","nonce":"{nonce_b64}"}}"#).into(),
            ))
            .await
            .unwrap();
            let auth: serde_json::Value =
                serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(auth["type"], "auth");
            assert_eq!(auth["robot_id"], "test-robot");
            let pk = base64::engine::general_purpose::STANDARD
                .decode(auth["public_key"].as_str().unwrap())
                .unwrap();
            let sig = base64::engine::general_purpose::STANDARD
                .decode(auth["sig"].as_str().unwrap())
                .unwrap();
            let vk = VerifyingKey::from_bytes(pk.as_slice().try_into().unwrap()).unwrap();
            vk.verify(&nonce, &Signature::from_slice(&sig).unwrap())
                .expect("signature over nonce");
            ws.send(Message::Text(
                r#"{"type":"auth-ok","robot_id":"test-robot"}"#.into(),
            ))
            .await
            .unwrap();
            let ann: serde_json::Value =
                serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(ann["type"], "announce");
            assert_eq!(ann["p2p_hint"], "likely");
            ws.send(Message::Text(r#"{"type":"pilot-connecting","session_id":"s1","pilot_ip":"9.9.9.9","role":"driver","direction":"robot-listens"}"#.into())).await.unwrap();
            let acc: serde_json::Value =
                serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(acc["type"], "session-accepted");
            assert_eq!(acc["session_id"], "s1");
        }
    });

    let (handle, mut events) = seyd_signal_client::start(
        Config {
            signal_url: format!("ws://127.0.0.1:{port}/ws"),
            robot_id: "test-robot".into(),
            agent_version: "test".into(),
            heartbeat: Duration::from_secs(5),
        },
        Identity::generate(),
    );
    handle
        .announce(Announce {
            candidates: vec![],
            cert_fingerprints: vec![],
            alpns: vec!["h3".into()],
            nat_report: serde_json::json!({}),
            channels: vec![],
            p2p_hint: "likely".into(),
            max_sessions: 1,
            relay: true,
            webrtc: true,
            prefer_webrtc: false,
        })
        .await;

    let ev = tokio::time::timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev, Event::Connected);
    let ev = tokio::time::timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap();
    match ev {
        Event::PilotConnecting {
            session_id, role, ..
        } => {
            assert_eq!(session_id, "s1");
            assert_eq!(role, Role::Driver);
            handle.session_accepted("s1", "host");
        }
        other => panic!("unexpected {other:?}"),
    }
    tokio::time::timeout(Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap();
}

/// What the server does with a connection before it goes silent, holding the
/// socket open: what is left of one after the computer slept.
#[derive(Clone, Copy, PartialEq)]
enum Silent {
    BeforeChallenge,
    AfterSignIn,
}

async fn next(events: &mut tokio::sync::mpsc::Receiver<Event>) -> Event {
    tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("the client waits for ever")
        .unwrap()
}

/// The first connection goes silent, the second behaves. Returns once the
/// client has given up on the first and signed in on the second.
async fn leaves_a_silent_server(how: Silent) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    async fn greet(ws: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>) {
        let _ = ws
            .send(Message::Text(
                r#"{"type":"challenge","nonce":"AAAA"}"#.into(),
            ))
            .await;
        ws.next().await.unwrap().unwrap();
        let _ = ws
            .send(Message::Text(
                r#"{"type":"auth-ok","robot_id":"test-robot"}"#.into(),
            ))
            .await;
    }
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut silent = tokio_tungstenite::accept_async(tcp).await.unwrap();
        if how == Silent::AfterSignIn {
            greet(&mut silent).await;
        }
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        greet(&mut ws).await;
        while ws.next().await.is_some() {} // reading answers the pings
        drop(silent);
    });
    let (_handle, mut events) = seyd_signal_client::start(
        Config {
            signal_url: format!("ws://127.0.0.1:{port}/ws"),
            robot_id: "test-robot".into(),
            agent_version: "test".into(),
            heartbeat: Duration::from_millis(100),
        },
        Identity::generate(),
    );
    if how == Silent::AfterSignIn {
        assert_eq!(next(&mut events).await, Event::Connected);
    }
    assert_eq!(next(&mut events).await, Event::Disconnected);
    assert_eq!(next(&mut events).await, Event::Connected);
    // A server that answers is kept, however little it has to say.
    assert!(
        tokio::time::timeout(Duration::from_secs(1), events.recv())
            .await
            .is_err(),
        "left a server that answers"
    );
}

#[tokio::test]
async fn gives_up_on_a_server_that_never_greets() {
    leaves_a_silent_server(Silent::BeforeChallenge).await;
}

#[tokio::test]
async fn gives_up_on_a_server_that_goes_silent() {
    leaves_a_silent_server(Silent::AfterSignIn).await;
}
