// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! A real agent and a real pilot, with a signal server of a few lines between them.

use super::*;
use crate::channels::{ChannelKind, Delivery};
use crate::{Agent, AgentConfig, AgentEvent, VideoFrame};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

type Ws = WebSocketStream<TcpStream>;

/// What the offer does to the robot's announcement.
#[derive(Clone, Copy, PartialEq)]
enum Path {
    Direct,
    /// No address, so only the relay is left.
    Relay,
}

async fn hear(ws: &mut Ws) -> Option<Value> {
    loop {
        match ws.next().await?.ok()? {
            Message::Text(t) => return serde_json::from_str(&t).ok(),
            Message::Close(_) => return None,
            _ => {}
        }
    }
}

async fn say(ws: &mut Ws, v: Value) {
    let _ = ws.send(Message::Text(v.to_string().into())).await;
}

/// One robot, pilots one after another, and a relay that copies frames.
async fn cloud(path: Path) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("ws://{}", l.local_addr().unwrap());
    let relay_url = format!("{base}/relay");
    let (announced, announce) = watch::channel(None::<Value>);
    let announced = Arc::new(announced);
    let (to_robot, _) = tokio::sync::broadcast::channel::<Value>(16);
    let waiting = Arc::new(tokio::sync::Mutex::new(None::<Ws>));
    tokio::spawn(async move {
        let mut n = 0;
        while let Ok((tcp, _)) = l.accept().await {
            n += 1;
            let (announced, mut announce) = (announced.clone(), announce.clone());
            let (to_robot, waiting, relay_url) =
                (to_robot.clone(), waiting.clone(), relay_url.clone());
            tokio::spawn(async move {
                // The request for a session token is plain HTTP: no token here.
                let mut head = [0; 4];
                tcp.peek(&mut head).await.unwrap();
                if &head == b"POST" {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut tcp = tcp;
                    let _ = tcp.read(&mut [0; 4096]).await;
                    let _ = tcp
                        .write_all(
                            b"HTTP/1.1 404 No\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                        )
                        .await;
                    return;
                }
                let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                // A robot waits to be challenged; the others speak first.
                let first = tokio::time::timeout(Duration::from_millis(150), hear(&mut ws)).await;
                let Ok(first) = first else {
                    say(&mut ws, json!({"type": "challenge", "nonce": "AAAA"})).await;
                    let mut orders = to_robot.subscribe();
                    loop {
                        tokio::select! {
                            m = hear(&mut ws) => match m {
                                Some(m) if m["type"] == "auth" => say(&mut ws, json!({"type": "auth-ok", "robot_id": "r"})).await,
                                Some(m) if m["type"] == "announce" => { announced.send_replace(Some(m)); }
                                Some(_) => {}
                                None => return,
                            },
                            Ok(o) = orders.recv() => say(&mut ws, o).await,
                        }
                    }
                };
                let Some(first) = first else { return };
                if first["type"] == "relay-attach" {
                    if first["party"] == "pilot" {
                        let open = json!({"type": "relay-open", "session_id": first["session_id"], "relay_url": relay_url, "url": relay_url, "token": "t"});
                        *waiting.lock().await = Some(ws);
                        let _ = to_robot.send(open);
                        return;
                    }
                    let mut pilot = waiting.lock().await.take().unwrap();
                    for w in [&mut ws, &mut pilot] {
                        say(w, json!({"type": "relay-attached"})).await;
                    }
                    loop {
                        tokio::select! {
                            Some(Ok(m)) = ws.next() => if pilot.send(m).await.is_err() { return },
                            Some(Ok(m)) = pilot.next() => if ws.send(m).await.is_err() { return },
                            else => return,
                        }
                    }
                }
                assert_eq!(
                    (&first["type"], &first["role"]),
                    (&json!("auth"), &json!("pilot"))
                );
                say(&mut ws, json!({"type": "auth-ok", "subject": "anonymous"})).await;
                while let Some(m) = hear(&mut ws).await {
                    if m["type"] != "connect" {
                        continue;
                    }
                    let a = announce
                        .wait_for(Option::is_some)
                        .await
                        .unwrap()
                        .clone()
                        .unwrap();
                    let id = format!("s{n}");
                    let _ = to_robot.send(json!({"type": "pilot-connecting", "session_id": id, "pilot_ip": "127.0.0.1", "role": "driver", "direction": "robot-listens"}));
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    let candidates = match path {
                        Path::Direct => a["candidates"].clone(),
                        Path::Relay => json!([]),
                    };
                    say(&mut ws, json!({
                        "type": "offer", "session_id": id, "role": "driver", "candidates": candidates,
                        "cert_fingerprints": a["cert_fingerprints"], "p2p_hint": "lan-only",
                        "relay": {"url": relay_url, "token": "t"}, "resume": "again",
                    })).await;
                }
            });
        }
    });
    format!("{base}/ws")
}

fn channel(id: u8, kind: ChannelKind, name: &str, delivery: Delivery) -> ChannelSpec {
    ChannelSpec {
        id,
        kind,
        name: name.into(),
        codec: if id == 1 { "avc1.42001f" } else { "" }.into(),
        fps: 30,
        layers: vec![],
        max_bitrate_kbps: 0,
        delivery,
        max_message_bytes: 0,
        retain: false,
        max_age_ms: None,
        deadline_ms: if name == "position" { 300 } else { 0 },
    }
}

async fn robot(signal_url: &str) -> (Agent, mpsc::Receiver<AgentEvent>, std::path::PathBuf) {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let key = std::env::temp_dir().join(format!("seyd-pilot-{}-{n}.key", std::process::id()));
    // Let go of again before the robot takes it.
    let port = std::net::UdpSocket::bind("127.0.0.1:0")
        .and_then(|s| s.local_addr())
        .unwrap()
        .port();
    let (agent, events) = Agent::start(AgentConfig {
        robot_id: "r".into(),
        signal_url: signal_url.into(),
        credential_path: key.clone(),
        quic_port: port,
        ipv6: false,
        port_mapping: false,
        host_override: Some("127.0.0.1".into()),
        allow_anonymous_pilots: true,
        channels: vec![
            channel(1, ChannelKind::Video, "main", Delivery::Latest),
            channel(2, ChannelKind::Sensor, "position", Delivery::Latest),
            channel(3, ChannelKind::Sensor, "log", Delivery::Every),
            channel(4, ChannelKind::Command, "drive", Delivery::Latest),
            channel(5, ChannelKind::Command, "mission", Delivery::Every),
        ],
        ..AgentConfig::default()
    })
    .await
    .unwrap();
    (agent, events, key)
}

fn pilot(signal_url: &str) -> (Pilot, mpsc::Receiver<PilotEvent>) {
    Pilot::start(PilotConfig {
        signal_url: signal_url.into(),
        robot_id: "r".into(),
        ..PilotConfig::default()
    })
}

async fn until<T, R>(rx: &mut mpsc::Receiver<T>, mut pick: impl FnMut(T) -> Option<R>) -> R {
    let wait = async {
        loop {
            if let Some(r) = pick(rx.recv().await.expect("the other side ended")) {
                return r;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(15), wait)
        .await
        .expect("nothing came")
}

fn connected(e: PilotEvent) -> Option<(Role, String, Option<String>)> {
    match e {
        PilotEvent::Connected {
            role,
            path_label,
            relayed,
            ..
        } => Some((role, path_label, relayed)),
        _ => None,
    }
}

fn message(on: u8) -> impl FnMut(PilotEvent) -> Option<Bytes> {
    move |e| match e {
        PilotEvent::Message { channel, payload } if channel == on => Some(payload),
        PilotEvent::MessageGap { .. } => panic!("{e:?}"),
        _ => None,
    }
}

fn command(on: u8) -> impl FnMut(AgentEvent) -> Option<Bytes> {
    move |e| match e {
        AgentEvent::Command { channel, payload } if channel == on => Some(payload),
        _ => None,
    }
}

/// Everything a session carries, both ways.
async fn carries(path: Path) -> Option<String> {
    let url = cloud(path).await;
    let (agent, mut robot_events, key) = robot(&url).await;
    let (pilot, mut events) = pilot(&url);
    assert_eq!(
        pilot.send(4, Bytes::from_static(b"early")),
        Err(CommandError::NotConnected)
    );
    let (role, _, relayed) = until(&mut events, connected).await;
    assert_eq!(role, Role::Driver);

    // A picture of many chunks, and one of few.
    for (i, len) in [60_000usize, 700].into_iter().enumerate() {
        let data: Vec<u8> = (0..len).map(|b| (b * 7) as u8).collect();
        agent.push_video(
            1,
            VideoFrame {
                data: data.clone().into(),
                keyframe: i == 0,
                capture_ts_us: 5_000 + i as u64,
            },
        );
        let f = until(&mut events, |e| match e {
            PilotEvent::Frame { channel: 1, frame } => Some(frame),
            _ => None,
        });
        let f = f.await;
        assert!(f.data == data && f.keyframe == (i == 0) && !f.after_gap);
        assert_eq!(f.capture_ts_us, 5_000 + i as u64);
    }

    // `latest`, in a datagram and too large for one; `every`, in order.
    for len in [10, 9_000] {
        agent.push_message(2, &vec![len as u8; len]).unwrap();
        assert_eq!(until(&mut events, message(2)).await, vec![len as u8; len]);
        pilot.send(4, vec![len as u8; len].into()).unwrap();
        assert_eq!(
            until(&mut robot_events, command(4)).await,
            vec![len as u8; len]
        );
    }
    for i in 0..50u8 {
        agent.push_message(3, &[i; 300]).unwrap();
        pilot.send(5, vec![i; 300].into()).unwrap();
    }
    for i in 0..50u8 {
        assert_eq!(until(&mut events, message(3)).await, vec![i; 300]);
        assert_eq!(until(&mut robot_events, command(5)).await, vec![i; 300]);
    }

    // The sensor with a deadline went quiet, and comes back (ADR 0018).
    let silence = |e| match e {
        PilotEvent::Silence { channel: 2, silent } => Some(silent),
        _ => None,
    };
    assert!(until(&mut events, silence).await);
    agent.push_message(2, b"back").unwrap();
    assert!(!until(&mut events, silence).await);

    assert_eq!(
        pilot.send(2, Bytes::new()),
        Err(CommandError::UnknownChannel(2))
    );
    // Leaving is said, not found out.
    let began = Instant::now();
    drop(pilot);
    until(&mut robot_events, |e| match e {
        AgentEvent::SessionEnded { .. } => Some(()),
        _ => None,
    })
    .await;
    assert!(began.elapsed() < Duration::from_secs(1));
    agent.stop();
    let _ = std::fs::remove_file(key);
    relayed
}

#[tokio::test]
async fn a_program_drives_a_robot_directly() {
    assert_eq!(carries(Path::Direct).await, None);
}

#[tokio::test]
async fn without_a_direct_path_it_is_relayed_and_says_so() {
    let why = carries(Path::Relay).await;
    assert_eq!(why.as_deref(), Some("the robot has no address to offer"));
}

#[tokio::test]
async fn it_comes_back_after_a_lost_robot_but_not_after_being_sent_away() {
    let url = cloud(Path::Direct).await;
    let (agent, mut robot_events, key) = robot(&url).await;
    let (pilot, mut events) = pilot(&url);
    until(&mut events, connected).await;
    agent.stop();
    drop(agent);
    until(&mut events, |e| {
        matches!(e, PilotEvent::Disconnected { .. }).then_some(())
    })
    .await;
    assert!(pilot.send(4, Bytes::new()).is_err());
    let _ = std::fs::remove_file(key);
    while robot_events.try_recv().is_ok() {}

    let (agent, mut robot_events, key) = robot(&url).await;
    until(&mut events, connected).await;
    let id = until(&mut robot_events, |e| match e {
        AgentEvent::SessionStarted { signal_id, .. } => Some(signal_id),
        _ => None,
    });
    assert!(agent.end_session(&id.await, "time-limit"));
    let reason = until(&mut events, |e| match e {
        PilotEvent::Ended { reason } => Some(reason),
        _ => None,
    });
    assert_eq!(reason.await, "time-limit");
    assert!(events.recv().await.is_none(), "that was the last event");
    agent.stop();
    let _ = std::fs::remove_file(key);
}
