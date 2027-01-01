// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! TCP source for sensor channels: each message is preceded by its length, a
//! u32 in network byte order. Any number of programs may connect.

use bytes::Bytes;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

pub async fn run(addr: String, limit: usize, tx: mpsc::Sender<Bytes>) {
    let listener = match TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) => {
            tracing::error!(%addr, error = %e, "message input: bind failed");
            return;
        }
    };
    tracing::info!(%addr, "message input listening (tcp)");
    serve(listener, limit, tx).await
}

async fn serve(listener: TcpListener, limit: usize, tx: mpsc::Sender<Bytes>) {
    loop {
        match listener.accept().await {
            Ok((mut stream, from)) => {
                let tx = tx.clone();
                tokio::spawn(async move {
                    if let Err(e) = read(&mut stream, limit, tx).await {
                        tracing::warn!(%from, "message input closed: {e}");
                    }
                });
            }
            Err(e) => {
                // Out of file descriptors, most likely: do not spin on it.
                tracing::warn!(error = %e, "message input: accept failed");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

/// Read messages until the connection ends between two of them. A length over
/// `limit` ends it too: what follows cannot be trusted to be a message.
async fn read<R: AsyncRead + Unpin>(
    r: &mut R,
    limit: usize,
    tx: mpsc::Sender<Bytes>,
) -> anyhow::Result<()> {
    loop {
        let mut head = [0u8; 4];
        if r.read(&mut head[..1]).await? == 0 {
            return Ok(());
        }
        r.read_exact(&mut head[1..]).await?;
        let len = u32::from_be_bytes(head) as usize;
        if len > limit {
            anyhow::bail!(
                "a message of {len} bytes is over the channel's limit of {limit}. Each message \
                 must be preceded by its length as 4 bytes, most significant first"
            );
        }
        // Grows with what arrives rather than with what was claimed.
        let mut message = Vec::with_capacity(len.min(64 * 1024));
        let n = (&mut *r).take(len as u64).read_to_end(&mut message).await?;
        if n < len {
            anyhow::bail!("it ended {n} bytes into a message of {len}");
        }
        if tx.send(message.into()).await.is_err() {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpStream;

    #[tokio::test]
    async fn messages_of_any_size_arrive_whole_and_a_bad_length_ends_the_connection() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        tokio::spawn(serve(l, 300_000, tx));
        let framed = |m: &[u8]| [&(m.len() as u32).to_be_bytes(), m].concat();

        let mut a = TcpStream::connect(addr).await.unwrap();
        let bytes = [framed(b"one"), framed(b""), framed(&[7; 300_000])].concat();
        for piece in [&bytes[..2], &bytes[2..9], &bytes[9..]] {
            a.write_all(piece).await.unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(rx.recv().await.unwrap(), "one");
        assert_eq!(rx.recv().await.unwrap(), "");
        assert_eq!(rx.recv().await.unwrap(), vec![7; 300_000]);

        // Text by mistake: refused, and other connections are not affected.
        let mut b = TcpStream::connect(addr).await.unwrap();
        b.write_all(b"{\"no\":\"length\"}").await.unwrap();
        let mut end = [0u8; 1];
        assert!(matches!(b.read(&mut end).await, Ok(0) | Err(_)));
        // Cut off half way: nothing is delivered.
        let mut c = TcpStream::connect(addr).await.unwrap();
        c.write_all(&framed(b"never whole")[..8]).await.unwrap();
        drop(c);
        a.write_all(&framed(b"two")).await.unwrap();
        assert_eq!(rx.recv().await.unwrap(), "two");
    }
}
