// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! Where commands go: one UDP datagram per command, or a TCP connection to the
//! robot's program with each command preceded by its length (u32, network byte
//! order).
//!
//! A command that cannot be handed over now is dropped and reported, never kept
//! for later: a program that restarts must not be met by old orders.

use bytes::Bytes;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

/// How long the program may take no bytes at all before it counts as stuck.
const STUCK: Duration = Duration::from_secs(2);
const RECONNECT: Duration = Duration::from_millis(500);

pub enum Output {
    Udp {
        sock: Arc<UdpSocket>,
        addr: String,
    },
    Tcp {
        queue: mpsc::UnboundedSender<Bytes>,
        queued: Arc<AtomicUsize>,
        limit: usize,
    },
}

impl Output {
    /// Connect to `addr`, and again whenever the connection ends. `lost` gets
    /// the number of commands dropped after they were accepted by `send`.
    pub fn tcp(addr: String, max_message: usize, lost: impl Fn(u32) + Send + 'static) -> Self {
        let (queue, rx) = mpsc::unbounded_channel();
        let queued = Arc::new(AtomicUsize::new(0));
        tokio::spawn(run(addr, rx, queued.clone(), lost));
        Output::Tcp {
            queue,
            queued,
            limit: (4 * 1024 * 1024).max(2 * max_message),
        }
    }

    /// Hand over a command without waiting. `false` when it was dropped.
    pub fn send(&self, command: Bytes) -> bool {
        match self {
            Output::Udp { sock, addr } => match sock.send_to(&command, addr) {
                Ok(_) => true,
                Err(e) => {
                    tracing::warn!(%addr, bytes = command.len(), error = %e, "command output failed");
                    false
                }
            },
            Output::Tcp {
                queue,
                queued,
                limit,
            } => {
                let len = command.len();
                if queued.fetch_add(len, Ordering::Relaxed) + len > *limit {
                    queued.fetch_sub(len, Ordering::Relaxed);
                    return false;
                }
                queue.send(command).is_ok()
            }
        }
    }
}

async fn run(
    addr: String,
    mut rx: mpsc::UnboundedReceiver<Bytes>,
    queued: Arc<AtomicUsize>,
    lost: impl Fn(u32),
) {
    loop {
        // Connecting, or waiting to try again: commands are dropped meanwhile.
        let connect = async {
            let mut said = false;
            loop {
                match tokio::time::timeout(STUCK, TcpStream::connect(&addr)).await {
                    Ok(Ok(s)) => return s,
                    _ => {
                        if !std::mem::replace(&mut said, true) {
                            tracing::warn!(%addr, "command output: nobody listens; trying again until somebody does");
                        }
                        tokio::time::sleep(RECONNECT).await;
                    }
                }
            }
        };
        tokio::pin!(connect);
        let stream = loop {
            tokio::select! {
                biased;
                s = &mut connect => break s,
                c = rx.recv() => {
                    let Some(c) = c else { return };
                    queued.fetch_sub(c.len(), Ordering::Relaxed);
                    lost(1);
                }
            }
        };
        tracing::info!(%addr, "command output connected");
        let _ = stream.set_nodelay(true);
        let (mut from, mut to) = stream.into_split();
        let mut ignored = [0u8; 256];
        loop {
            tokio::select! {
                biased;
                // The program closed: seen here, not by a write that seems to work.
                r = from.read(&mut ignored) => if matches!(r, Ok(0) | Err(_)) { break },
                c = rx.recv() => {
                    let Some(c) = c else { return };
                    let sent = write(&mut to, &c).await;
                    queued.fetch_sub(c.len(), Ordering::Relaxed);
                    if !sent {
                        lost(1);
                        break;
                    }
                }
            }
        }
        // What waited behind a stuck program is old by now.
        let mut dropped = 0;
        while let Ok(c) = rx.try_recv() {
            queued.fetch_sub(c.len(), Ordering::Relaxed);
            dropped += 1;
        }
        if dropped > 0 {
            lost(dropped);
        }
        tracing::warn!(%addr, dropped, "command output closed");
    }
}

async fn write(to: &mut (impl tokio::io::AsyncWrite + Unpin), command: &[u8]) -> bool {
    let framed = [&(command.len() as u32).to_be_bytes(), command].concat();
    for piece in framed.chunks(16 * 1024) {
        let write = tokio::time::timeout(STUCK, to.write_all(piece));
        if !matches!(write.await, Ok(Ok(()))) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    async fn next(s: &mut TcpStream) -> Vec<u8> {
        let read = async {
            let n = s.read_u32().await.unwrap();
            let mut b = vec![0; n as usize];
            s.read_exact(&mut b).await.unwrap();
            b
        };
        tokio::time::timeout(Duration::from_secs(5), read)
            .await
            .expect("no command")
    }

    async fn output(l: &TcpListener) -> (Output, mpsc::UnboundedReceiver<u32>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let addr = l.local_addr().unwrap().to_string();
        let o = Output::tcp(addr, 1 << 20, move |n| {
            let _ = tx.send(n);
        });
        (o, rx)
    }

    #[tokio::test]
    async fn commands_go_to_the_program_that_listens_and_none_wait_for_one_that_does_not() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let (o, mut lost) = output(&l).await;
        let (mut s, _) = l.accept().await.unwrap();
        assert!(o.send("dock".into()) && o.send(vec![5; 900_000].into()));
        assert_eq!(next(&mut s).await, b"dock");
        assert_eq!(next(&mut s).await, vec![5; 900_000]);

        // The program goes away: the next command is lost, and said to be.
        drop((s, l));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(o.send("lost".into()));
        assert_eq!(lost.recv().await, Some(1));
        // It comes back, and is not met by what it missed.
        let l = TcpListener::bind(addr).await.unwrap();
        let (mut s, _) = l.accept().await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(o.send("park".into()));
        assert_eq!(next(&mut s).await, b"park");
        assert!(lost.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_program_that_stops_reading_is_dropped_with_what_waited() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (o, mut lost) = output(&l).await;
        let (stuck, _) = l.accept().await.unwrap();
        let mut accepted = 0;
        while o.send(vec![0; 1 << 20].into()) {
            accepted += 1;
            tokio::task::yield_now().await;
            assert!(accepted < 100, "no limit");
        }
        assert!(accepted >= 4);
        let (mut s, _) = tokio::time::timeout(Duration::from_secs(6), l.accept())
            .await
            .expect("still waiting for the stuck one")
            .unwrap();
        assert!(lost.recv().await.unwrap() >= 1);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(o.send("fresh".into()));
        assert_eq!(next(&mut s).await, b"fresh");
        drop(stuck);
    }
}
