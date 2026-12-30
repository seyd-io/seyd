// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! The cloud relay backend of [`Session`] (ADR 0010).
//!
//! When no candidate connected, the pilot may ask the signal server to carry
//! the session: each party opens one WebSocket to the relay, the cloud pairs
//! them by session id and forwards binary frames verbatim. The frames are the
//! very bytes that would have been QUIC datagrams and control-stream bytes:
//!
//! | byte 0 | rest |
//! |---|---|
//! | `1` | one datagram (a chunk, exactly as `send_datagram` would have sent it) |
//! | `2` | a segment of the control stream (NDJSON bytes, any split) |
//! | `3` | a piece of a one-way stream: number u32 BE, flags u8, bytes (ADR 0013) |
//!
//! Each side numbers the streams it opens from 1 and announces each with an
//! empty piece, in order, so a number at or below the highest seen is never a
//! new stream. Flag `1` ends a stream, flag `2` resets it. A peer that knows no
//! kind `3` ignores it.
//!
//! Nothing above the transport knows the difference: the engine's admission
//! control still measures a queued backlog against the profile's threshold,
//! and the pilot's reassembler still assembles chunks. The relay is TCP, so
//! loss is retransmitted rather than repaired by FEC, and a congested leg
//! shows up as backlog here (`send_buffer_queued`) instead of as QUIC loss.

use crate::session::{ControlReader, ControlWriter, PathStats, SendError, Session};
use crate::stream::{Rx, StreamClosed, StreamReceiver, MAX_INBOUND};
use bytes::{Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, ReadBuf};
use tokio::sync::{mpsc, oneshot, watch, Notify, OwnedSemaphorePermit, Semaphore};
use tokio_tungstenite::tungstenite::Message;

pub const KIND_DATAGRAM: u8 = 1;
pub const KIND_CONTROL: u8 = 2;
pub const KIND_STREAM: u8 = 3;

/// How long a closing session may take to send what is queued.
const CLOSE_GRACE: Duration = Duration::from_secs(1);

const FLAG_FIN: u8 = 1;
const FLAG_RESET: u8 = 2;
/// Kind, stream number, flags.
const STREAM_HEADER: usize = 6;
/// Everything shares one TCP connection, so a stream goes out in pieces with
/// room for video between them.
const STREAM_PIECE: usize = 16 * 1024;
/// Stream bytes received and not yet read, over the whole session. The relay
/// has no per-stream flow control; past this the stream is broken off.
const MAX_STREAM_BACKLOG: usize = 4 * 1024 * 1024;

/// How long the cloud gets to pair us with the pilot.
const ATTACH_TIMEOUT: Duration = Duration::from_secs(10);
/// A relayed datagram may be as large as a WebSocket frame; the engine's
/// chunk length is what actually bounds it.
const MAX_DATAGRAM: usize = 60_000;

enum Out {
    /// A complete frame (kind byte included) and, for datagrams, the payload
    /// bytes to release from the queued count once it has been written.
    Frame(Bytes, usize),
    /// A piece of a one-way stream. The permit is released once it is written.
    Piece(Bytes, Option<OwnedSemaphorePermit>),
    Close(String),
}

#[derive(Default)]
struct RttSample {
    rtt_ms: f64,
    min_rtt_ms: f64,
}

struct Rate {
    at: Instant,
    bytes: u64,
}

pub struct Relay {
    out: mpsc::UnboundedSender<Out>,
    /// Datagram payload bytes handed to the writer task and not yet written.
    queued: Arc<AtomicUsize>,
    capacity: usize,
    bytes_tx: Arc<AtomicU64>,
    rtt: Arc<Mutex<RttSample>>,
    rate: Mutex<Rate>,
    closed: watch::Receiver<bool>,
    /// The number of the last stream opened from this side.
    last_stream: Mutex<u32>,
    /// One piece on its way at a time, whichever stream it is from: the next
    /// waits until this one is written, behind any video queued meanwhile.
    piece: Arc<Semaphore>,
    stop: Arc<Notify>,
}

fn piece(number: u32, flags: u8, data: &[u8]) -> Bytes {
    let mut f = BytesMut::with_capacity(STREAM_HEADER + data.len());
    f.extend_from_slice(&[KIND_STREAM]);
    f.extend_from_slice(&number.to_be_bytes());
    f.extend_from_slice(&[flags]);
    f.extend_from_slice(data);
    f.freeze()
}

pub(crate) struct RelayStreamSender {
    number: u32,
    out: mpsc::UnboundedSender<Out>,
    piece: Arc<Semaphore>,
}

impl RelayStreamSender {
    pub(crate) async fn write(&mut self, data: Bytes) -> Result<(), StreamClosed> {
        for part in data.chunks(STREAM_PIECE) {
            let permit = self.piece.clone().acquire_owned().await;
            let permit = permit.map_err(|_| StreamClosed)?;
            self.out
                .send(Out::Piece(piece(self.number, 0, part), Some(permit)))
                .map_err(|_| StreamClosed)?;
        }
        Ok(())
    }

    pub(crate) fn finish(&mut self) {
        let _ = self
            .out
            .send(Out::Piece(piece(self.number, FLAG_FIN, &[]), None));
    }

    pub(crate) fn reset(&mut self) {
        let _ = self
            .out
            .send(Out::Piece(piece(self.number, FLAG_RESET, &[]), None));
    }
}

enum In {
    Data(Bytes),
    Fin,
}

/// Reads what the relay task sorts out of the socket. The task dropping its
/// end without `Fin` is a reset, or the end of the session.
pub(crate) struct RelayStreamReceiver {
    rx: mpsc::UnboundedReceiver<In>,
    backlog: Arc<AtomicUsize>,
    current: Bytes,
    finished: bool,
}

impl AsyncRead for RelayStreamReceiver {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        while self.current.is_empty() {
            if self.finished {
                return Poll::Ready(Ok(()));
            }
            match std::task::ready!(self.rx.poll_recv(cx)) {
                Some(In::Data(b)) => self.current = b,
                Some(In::Fin) => self.finished = true,
                None => return Poll::Ready(Err(std::io::ErrorKind::ConnectionReset.into())),
            }
        }
        let n = self.current.len().min(buf.remaining());
        let part = self.current.split_to(n);
        buf.put_slice(&part);
        self.backlog.fetch_sub(n, Ordering::Relaxed);
        Poll::Ready(Ok(()))
    }
}

impl Drop for RelayStreamReceiver {
    fn drop(&mut self) {
        self.rx.close();
        let mut left = self.current.len();
        while let Ok(i) = self.rx.try_recv() {
            if let In::Data(b) = i {
                left += b.len();
            }
        }
        self.backlog.fetch_sub(left, Ordering::Relaxed);
    }
}

/// Sorts incoming pieces into streams.
struct Inbound {
    open: HashMap<u32, mpsc::UnboundedSender<In>>,
    highest: u32,
    backlog: Arc<AtomicUsize>,
    streams: mpsc::Sender<StreamReceiver>,
}

impl Inbound {
    fn new(streams: mpsc::Sender<StreamReceiver>) -> Self {
        Self {
            open: HashMap::new(),
            highest: 0,
            backlog: Arc::default(),
            streams,
        }
    }

    fn piece(&mut self, frame: Bytes) {
        if frame.len() < STREAM_HEADER {
            return;
        }
        let number = u32::from_be_bytes(frame[1..5].try_into().unwrap());
        let flags = frame[5];
        let data = frame.slice(STREAM_HEADER..);
        if number > self.highest {
            self.highest = number;
            self.open.retain(|_, tx| !tx.is_closed());
            if self.open.len() >= MAX_INBOUND {
                return;
            }
            let (tx, rx) = mpsc::unbounded_channel();
            let receiver = StreamReceiver(Rx::Relay(RelayStreamReceiver {
                rx,
                backlog: self.backlog.clone(),
                current: Bytes::new(),
                finished: false,
            }));
            if self.streams.try_send(receiver).is_err() {
                return;
            }
            self.open.insert(number, tx);
        }
        let Some(tx) = self.open.get(&number) else {
            return; // refused, reset or finished earlier
        };
        let mut keep = flags & (FLAG_FIN | FLAG_RESET) == 0;
        if !data.is_empty() {
            let len = data.len();
            let queued = self.backlog.fetch_add(len, Ordering::Relaxed);
            if queued + len > MAX_STREAM_BACKLOG || tx.send(In::Data(data)).is_err() {
                self.backlog.fetch_sub(len, Ordering::Relaxed);
                self.open.remove(&number);
                return;
            }
        }
        if flags & FLAG_RESET == 0 && flags & FLAG_FIN != 0 {
            let _ = tx.send(In::Fin);
            keep = false;
        }
        if !keep {
            self.open.remove(&number);
        }
    }
}

impl Relay {
    pub(crate) fn open_stream(&self) -> Result<RelayStreamSender, StreamClosed> {
        // Held across the send, so numbers reach the peer in order.
        let mut last = self.last_stream.lock().unwrap();
        *last += 1;
        self.out
            .send(Out::Piece(piece(*last, 0, &[]), None))
            .map_err(|_| StreamClosed)?;
        Ok(RelayStreamSender {
            number: *last,
            out: self.out.clone(),
            piece: self.piece.clone(),
        })
    }

    pub fn max_datagram_size(&self) -> usize {
        MAX_DATAGRAM
    }

    pub fn send_buffer_space(&self) -> usize {
        self.capacity
            .saturating_sub(self.queued.load(Ordering::Relaxed))
    }

    pub fn send_buffer_queued(&self) -> usize {
        self.queued.load(Ordering::Relaxed)
    }

    pub fn send_datagram(&self, payload: Bytes) -> Result<(), SendError> {
        if *self.closed.borrow() {
            return Err(SendError::Closed);
        }
        if payload.len() > MAX_DATAGRAM {
            return Err(SendError::TooLarge);
        }
        // Reserve before queueing so two frames in flight cannot both pass the
        // check against the same free space.
        let len = payload.len();
        let queued = self.queued.fetch_add(len, Ordering::Relaxed);
        if queued + len > self.capacity {
            self.queued.fetch_sub(len, Ordering::Relaxed);
            return Err(SendError::Blocked);
        }
        let mut frame = BytesMut::with_capacity(len + 1);
        frame.extend_from_slice(&[KIND_DATAGRAM]);
        frame.extend_from_slice(&payload);
        if self.out.send(Out::Frame(frame.freeze(), len)).is_err() {
            self.queued.fetch_sub(len, Ordering::Relaxed);
            return Err(SendError::Closed);
        }
        Ok(())
    }

    pub fn stats(&self) -> PathStats {
        let rtt = self.rtt.lock().unwrap();
        let now = Instant::now();
        let mut rate = self.rate.lock().unwrap();
        let bytes = self.bytes_tx.load(Ordering::Relaxed);
        let dt = now.duration_since(rate.at).as_secs_f64();
        let delivery_kbps = if dt > 0.05 {
            ((bytes.saturating_sub(rate.bytes)) as f64 * 8.0 / dt / 1000.0) as u64
        } else {
            0
        };
        if dt > 0.05 {
            rate.at = now;
            rate.bytes = bytes;
        }
        PathStats {
            rtt_ms: rtt.rtt_ms,
            min_rtt_ms: rtt.min_rtt_ms,
            cwnd: 0,
            delivery_kbps,
            lost_packets: 0,
            current_mtu: 0,
        }
    }

    pub fn close(&self, reason: &str) {
        let _ = self.out.send(Out::Close(reason.to_string()));
        self.stop.notify_one();
    }

    pub async fn closed(&self) {
        let mut rx = self.closed.clone();
        while !*rx.borrow() {
            if rx.changed().await.is_err() {
                return;
            }
        }
    }
}

/// Dial the relay, attach to `session_id`, and wait until the cloud has
/// paired us with the pilot.
pub(crate) async fn connect(
    id: u64,
    url: &str,
    session_id: &str,
    token: &str,
    capacity: usize,
) -> anyhow::Result<Session> {
    let (ws, _) = tokio_tungstenite::connect_async(url).await?;
    let (mut sink, mut stream) = ws.split();
    let attach = serde_json::json!({
        "type": "relay-attach", "session_id": session_id, "token": token, "party": "robot",
    });
    sink.send(Message::Text(attach.to_string().into())).await?;
    let reply = tokio::time::timeout(ATTACH_TIMEOUT, async {
        loop {
            match stream.next().await {
                Some(Ok(Message::Text(t))) => {
                    let v: serde_json::Value = serde_json::from_str(&t)?;
                    return Ok::<_, anyhow::Error>(v);
                }
                Some(Ok(Message::Close(_))) | None => {
                    anyhow::bail!("relay closed before attaching")
                }
                Some(Ok(_)) => continue,
                Some(Err(e)) => return Err(e.into()),
            }
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("relay attach timed out"))??;
    match reply.get("type").and_then(|t| t.as_str()) {
        Some("relay-attached") => {}
        Some("denied") => anyhow::bail!(
            "relay denied: {}",
            reply
                .get("reason")
                .and_then(|r| r.as_str())
                .unwrap_or("unknown")
        ),
        other => anyhow::bail!("unexpected relay reply {other:?}"),
    }

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Out>();
    let (dg_tx, dg_rx) = mpsc::channel::<Bytes>(1024);
    let (ctl_tx, ctl_rx) = oneshot::channel::<(ControlReader, ControlWriter)>();
    let (st_tx, st_rx) = mpsc::channel::<StreamReceiver>(MAX_INBOUND);
    let mut inbound = Inbound::new(st_tx);
    let pieces = Arc::new(Semaphore::new(1));
    let stop = Arc::new(Notify::new());
    let (closed_tx, closed_rx) = watch::channel(false);
    let queued = Arc::new(AtomicUsize::new(0));
    let bytes_tx = Arc::new(AtomicU64::new(0));
    let rtt = Arc::new(Mutex::new(RttSample::default()));

    // The control stream is two byte pipes: what the engine writes is framed
    // out as `KIND_CONTROL`; what arrives as `KIND_CONTROL` is fed to what
    // the engine reads. The pilot speaks first, exactly as over QUIC.
    let (ctl_in_engine, mut ctl_in_task) = tokio::io::duplex(64 * 1024);
    let (ctl_out_engine, mut ctl_out_task) = tokio::io::duplex(64 * 1024);
    let reader: ControlReader = tokio::io::BufReader::new(Box::new(ctl_in_engine));
    let writer: ControlWriter = Box::new(ctl_out_engine);
    let _ = ctl_tx.send((reader, writer));

    let relay = Relay {
        out: out_tx,
        queued: queued.clone(),
        capacity,
        bytes_tx: bytes_tx.clone(),
        rtt: rtt.clone(),
        rate: Mutex::new(Rate {
            at: Instant::now(),
            bytes: 0,
        }),
        closed: closed_rx,
        last_stream: Mutex::new(0),
        piece: pieces.clone(),
        stop: stop.clone(),
    };

    tokio::spawn(async move {
        let mut ping = tokio::time::interval(Duration::from_secs(1));
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let epoch = Instant::now();
        let mut ctl_buf = vec![0u8; 16 * 1024];
        let mut dropped = 0u64;
        let work = async {
            loop {
                tokio::select! {
                    out = out_rx.recv() => {
                        match out {
                            Some(Out::Frame(frame, release)) => {
                                let len = frame.len() as u64;
                                let res = sink.send(Message::Binary(frame)).await;
                                if release > 0 {
                                    queued.fetch_sub(release, Ordering::Relaxed);
                                }
                                if res.is_err() {
                                    break "write failed".to_string();
                                }
                                bytes_tx.fetch_add(len, Ordering::Relaxed);
                            }
                            Some(Out::Piece(frame, _permit)) => {
                                let len = frame.len() as u64;
                                if sink.send(Message::Binary(frame)).await.is_err() {
                                    break "write failed".to_string();
                                }
                                bytes_tx.fetch_add(len, Ordering::Relaxed);
                            }
                            Some(Out::Close(reason)) => {
                                let _ = sink.send(Message::Close(None)).await;
                                break reason;
                            }
                            None => break "session dropped".to_string(),
                        }
                    }
                    n = ctl_out_task.read(&mut ctl_buf) => {
                        match n {
                            Ok(0) | Err(_) => break "control writer closed".to_string(),
                            Ok(n) => {
                                let mut frame = BytesMut::with_capacity(n + 1);
                                frame.extend_from_slice(&[KIND_CONTROL]);
                                frame.extend_from_slice(&ctl_buf[..n]);
                                if sink.send(Message::Binary(frame.freeze())).await.is_err() {
                                    break "write failed".to_string();
                                }
                            }
                        }
                    }
                    msg = stream.next() => {
                        match msg {
                            Some(Ok(Message::Binary(b))) => {
                                match b.first().copied() {
                                    Some(KIND_DATAGRAM) => {
                                        if dg_tx.try_send(b.slice(1..)).is_err() {
                                            dropped += 1;
                                        }
                                    }
                                    Some(KIND_CONTROL) => {
                                        let ok = ctl_in_task.write_all(&b[1..]).await.is_ok();
                                        if !ok {
                                            break "control reader closed".to_string();
                                        }
                                    }
                                    Some(KIND_STREAM) => inbound.piece(b),
                                    _ => {}
                                }
                            }
                            Some(Ok(Message::Pong(p))) => {
                                if p.len() == 8 {
                                    let sent = u64::from_be_bytes(p[..8].try_into().unwrap());
                                    let now = epoch.elapsed().as_micros() as u64;
                                    let ms = now.saturating_sub(sent) as f64 / 1000.0;
                                    let mut r = rtt.lock().unwrap();
                                    r.rtt_ms = ms;
                                    if r.min_rtt_ms == 0.0 || ms < r.min_rtt_ms {
                                        r.min_rtt_ms = ms;
                                    }
                                }
                            }
                            Some(Ok(Message::Text(t))) => {
                                // `relay-closed` and friends: the cloud ending the session.
                                tracing::debug!(session = id, msg = %t, "relay text");
                                if t.contains("relay-closed") || t.contains("denied") {
                                    break "relay closed".to_string();
                                }
                            }
                            Some(Ok(Message::Close(_))) | None => break "relay socket closed".to_string(),
                            Some(Ok(_)) => {}
                            Some(Err(e)) => break format!("relay error: {e}"),
                        }
                    }
                    _ = ping.tick() => {
                        let ts = (epoch.elapsed().as_micros() as u64).to_be_bytes();
                        if sink.send(Message::Ping(Bytes::copy_from_slice(&ts))).await.is_err() {
                            break "ping failed".to_string();
                        }
                    }
                }
            }
        };
        // A close waits its turn behind what is queued, and on a socket nobody
        // reads that turn never comes: a revoked pilot would keep its place.
        let forced = async {
            stop.notified().await;
            tokio::time::sleep(CLOSE_GRACE).await;
            "closed with data unsent".to_string()
        };
        let reason: String = tokio::select! { r = work => r, r = forced => r };
        if dropped > 0 {
            tracing::debug!(
                session = id,
                dropped,
                "relayed datagrams dropped (receiver slow)"
            );
        }
        tracing::info!(session = id, %reason, "relay session ended");
        pieces.close(); // a writer waiting for its turn must not wait forever
        let _ = closed_tx.send(true);
    });

    Ok(Session::from_relay(id, relay, dg_rx, ctl_rx, st_rx))
}

#[cfg(test)]
mod tests {
    use super::*;

    type Ws = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

    /// A session on one end; the raw socket, as the cloud and the pilot see
    /// it, on the other.
    async fn pair() -> (Session, Ws) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/relay", l.local_addr().unwrap());
        let robot = tokio::spawn(async move { connect(1, &url, "s", "t", 1 << 20).await });
        let (tcp, _) = l.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        ws.next().await.unwrap().unwrap();
        ws.send(Message::Text(r#"{"type":"relay-attached"}"#.into()))
            .await
            .unwrap();
        (robot.await.unwrap().unwrap(), ws)
    }

    async fn next_binary(ws: &mut Ws) -> Bytes {
        loop {
            if let Message::Binary(b) = ws.next().await.unwrap().unwrap() {
                return b;
            }
        }
    }

    #[tokio::test]
    async fn a_large_write_arrives_whole() {
        let (s, mut ws) = pair().await;
        let data = Bytes::from((0..1_000_000u32).map(|i| i as u8).collect::<Vec<_>>());
        let body = data.clone();
        let task = tokio::spawn(async move {
            let mut st = s.open_stream().await.unwrap();
            st.write(body).await.unwrap();
            st.finish();
            s // keep the session until the pilot has read it all
        });
        let mut got = Vec::new();
        loop {
            let f = next_binary(&mut ws).await;
            assert_eq!(&f[..5], [KIND_STREAM, 0, 0, 0, 1]);
            assert!(f.len() <= STREAM_HEADER + STREAM_PIECE);
            got.extend_from_slice(&f[STREAM_HEADER..]);
            if f[5] & FLAG_FIN != 0 {
                break;
            }
        }
        assert!(got == data);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn a_session_whose_pilot_reads_nothing_still_closes() {
        let (s, _ws) = pair().await;
        let mut st = s.open_stream().await.unwrap();
        // More than the sockets on both ends can hold.
        let stuck = st.write(Bytes::from(vec![0u8; 64 << 20]));
        let stuck = tokio::time::timeout(Duration::from_millis(500), stuck).await;
        assert!(stuck.is_err(), "the socket took everything");
        s.close(0, "revoked");
        tokio::time::timeout(Duration::from_secs(4), s.closed())
            .await
            .expect("closes although the socket is full");
    }

    /// The queue itself, with nobody writing it to a socket: whatever a stream
    /// has left, video queued now goes out after at most one piece.
    #[tokio::test]
    async fn video_waits_for_at_most_one_piece() {
        let (out, mut queue) = mpsc::unbounded_channel();
        let relay = Relay {
            out,
            queued: Arc::default(),
            capacity: 1 << 20,
            bytes_tx: Arc::default(),
            rtt: Arc::default(),
            rate: Mutex::new(Rate {
                at: Instant::now(),
                bytes: 0,
            }),
            closed: watch::channel(false).1,
            last_stream: Mutex::new(0),
            piece: Arc::new(Semaphore::new(1)),
            stop: Arc::default(),
        };
        let mut a = relay.open_stream().unwrap();
        let mut b = relay.open_stream().unwrap();
        let (_opened_a, _opened_b) = (queue.recv().await, queue.recv().await);
        let big = Bytes::from(vec![0u8; 10 * STREAM_PIECE]);
        let big_b = big.clone();
        tokio::spawn(async move { a.write(big).await });
        tokio::spawn(async move { b.write(big_b).await });
        for _ in 0..5 {
            let first = queue.recv().await.unwrap();
            assert!(matches!(first, Out::Piece(..)));
            relay.send_datagram(Bytes::from_static(b"video")).unwrap();
            tokio::task::yield_now().await;
            assert!(matches!(queue.try_recv(), Ok(Out::Frame(..))));
            assert!(queue.try_recv().is_err(), "a second piece is queued");
            drop(first); // written: the next piece may go
        }
    }

    #[tokio::test]
    async fn dropping_a_sender_resets_the_stream() {
        let (s, mut ws) = pair().await;
        let mut st = s.open_stream().await.unwrap();
        st.write(Bytes::from_static(b"half")).await.unwrap();
        drop(st);
        assert_eq!(next_binary(&mut ws).await[5], 0);
        assert_eq!(&next_binary(&mut ws).await[STREAM_HEADER..], b"half");
        assert_eq!(next_binary(&mut ws).await[5], FLAG_RESET);
    }

    #[tokio::test]
    async fn pilot_streams_are_sorted_and_a_reset_is_an_error() {
        let (s, mut ws) = pair().await;
        let mut streams = s.take_streams().unwrap();
        for f in [
            piece(1, 0, &[]),
            piece(2, 0, &[]),
            piece(1, 0, b"one "),
            piece(2, 0, b"tw"),
            piece(1, 0, b"whole"),
            piece(2, FLAG_RESET, &[]),
            piece(1, FLAG_FIN, &[]),
            piece(2, 0, b"o"), // late, for a stream already gone
        ] {
            ws.send(Message::Binary(f)).await.unwrap();
        }
        let (mut a, mut b) = (streams.recv().await.unwrap(), streams.recv().await.unwrap());
        let mut got = String::new();
        a.read_to_string(&mut got).await.unwrap();
        assert_eq!(got, "one whole");
        let mut half = Vec::new();
        let e = b.read_to_end(&mut half).await.unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset);
        assert!(streams.try_recv().is_err(), "no stream was opened twice");
    }

    #[test]
    fn an_unread_stream_cannot_fill_the_memory() {
        let (tx, mut rx) = mpsc::channel(MAX_INBOUND);
        let mut i = Inbound::new(tx);
        let block = vec![0u8; 1 << 20];
        for _ in 0..8 {
            i.piece(piece(1, 0, &block));
        }
        assert!(i.backlog.load(Ordering::Relaxed) <= MAX_STREAM_BACKLOG);
        assert!(i.open.is_empty(), "the stream was broken off");
        drop(rx.try_recv().unwrap());
        assert_eq!(i.backlog.load(Ordering::Relaxed), 0);
        for n in 2..200 {
            i.piece(piece(n, 0, &[]));
        }
        assert!(i.open.len() <= MAX_INBOUND);
    }

    #[tokio::test]
    async fn the_session_ending_ends_its_streams() {
        let (s, ws) = pair().await;
        let mut st = s.open_stream().await.unwrap();
        drop(ws);
        s.closed().await;
        let r = async {
            loop {
                st.write(Bytes::from_static(b"x")).await?;
            }
        };
        let r: Result<(), StreamClosed> = tokio::time::timeout(Duration::from_secs(5), r)
            .await
            .expect("a write must not hang");
        assert_eq!(r, Err(StreamClosed));
    }
}
