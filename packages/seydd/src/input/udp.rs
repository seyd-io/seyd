// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! UDP datagram source for sensor channels: one datagram = one message.

use bytes::Bytes;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

pub async fn run(addr: String, tx: mpsc::Sender<Bytes>) {
    let sock = match UdpSocket::bind(&addr).await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(%addr, error = %e, "message input: bind failed");
            return;
        }
    };
    tracing::info!(%addr, "message input listening");
    let mut buf = vec![0u8; 65536];
    while let Ok(n) = sock.recv(&mut buf).await {
        if tx.send(Bytes::copy_from_slice(&buf[..n])).await.is_err() {
            return;
        }
    }
}
