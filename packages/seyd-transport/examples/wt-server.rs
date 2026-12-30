// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! Echo server for the WebTransport spike: prints the certificate fingerprint,
//! echoes datagrams, and echoes control lines as `{"echo": <line>}`.
use seyd_transport::{session, Cert, Endpoint, TransportConfig};
use std::net::UdpSocket;
use tokio::io::AsyncReadExt;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let port: u16 = std::env::args()
        .nth(1)
        .map(|p| p.parse().unwrap())
        .unwrap_or(4433);
    let sock = UdpSocket::bind(("0.0.0.0", port))?;
    let cert = Cert::generate(&["127.0.0.1".parse()?])?;
    println!("FINGERPRINT {}", cert.fingerprint_hex());
    let ep = Endpoint::bind(vec![sock], &cert, TransportConfig::default())?;
    println!("LISTENING {:?}", ep.local_addrs());
    while let Some(s) = ep.accept().await {
        tokio::spawn(async move {
            let s = std::sync::Arc::new(s);
            println!("SESSION {} from {:?}", s.session_id(), s.remote_addr());
            let dg = s.clone();
            let mut rx = s.take_datagrams().unwrap();
            tokio::spawn(async move {
                while let Some(d) = rx.recv().await {
                    let _ = dg.send_datagram(d);
                }
            });
            // One-way streams: each comes back whole on a stream of its own;
            // one that is reset is reported on the next.
            let st = s.clone();
            let mut streams = s.take_streams().unwrap();
            tokio::spawn(async move {
                while let Some(mut r) = streams.recv().await {
                    let st = st.clone();
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        if r.read_to_end(&mut buf).await.is_err() {
                            buf = b"reset".to_vec();
                        }
                        if let Ok(mut w) = st.open_stream().await {
                            if w.write(buf.into()).await.is_ok() {
                                w.finish();
                            }
                        }
                        // And one the server abandons half way.
                        if let Ok(mut w) = st.open_stream().await {
                            let _ = w.write(bytes::Bytes::from_static(b"half")).await;
                            // Reset at once, the bytes and even the stream's
                            // header may never leave, and the browser rightly
                            // shows nothing. Let them arrive first.
                            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                            w.reset();
                        }
                    });
                }
            });
            if let Some((mut r, mut w)) = s.control().await {
                while let Some(line) = session::read_line(&mut r).await {
                    let reply = format!("{{\"echo\":{line}}}");
                    if session::write_line(&mut w, &reply).await.is_err() {
                        break;
                    }
                }
            }
            s.closed().await;
            println!("CLOSED {} stats={:?}", s.session_id(), s.stats());
        });
    }
    Ok(())
}
