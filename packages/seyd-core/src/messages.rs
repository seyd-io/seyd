// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! Messages on one-way streams (ADR 0013): the framing, the bounded queue
//! towards each pilot, and the reader for what a pilot sends.
//!
//! Layout on the wire: `docs/protocol/chunks.md`, "Messages on streams".

use bytes::{BufMut, Bytes, BytesMut};
use seyd_transport::{Session, StreamClosed, StreamReceiver, StreamSender};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::Notify;

const STREAM_VERSION: u8 = 1;
const MESSAGE_HEADER: usize = 12;
/// What an `every` channel may hold for one session, unless two of its largest
/// messages need more.
const MIN_QUEUE_BYTES: usize = 4 * 1024 * 1024;

/// Why a message was not accepted by `push_message`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MessageError {
    /// No sensor channel has this id.
    #[error("no sensor channel {0}")]
    UnknownChannel(u8),
    /// Larger than the channel's `max_message_bytes`, or, on a `latest`
    /// channel, than the one datagram it travels in towards at least one of
    /// the connected pilots.
    #[error("a message of {len} bytes is too large for channel {channel}")]
    TooLarge { channel: u8, len: usize },
}

/// Why messages on an `every` channel are missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapReason {
    /// The pilot discarded commands it had already numbered, so they will
    /// never come.
    Skipped,
    /// A pilot could not keep up and its queue of sensor messages was
    /// discarded. The other pilots are not affected.
    Overflow,
    /// The session ended with sensor messages still waiting to be sent.
    SessionEnded,
}

impl GapReason {
    /// The name used in `seydd`'s events: `skipped`, `overflow` or
    /// `session-ended`.
    pub fn as_str(self) -> &'static str {
        match self {
            GapReason::Skipped => "skipped",
            GapReason::Overflow => "overflow",
            GapReason::SessionEnded => "session-ended",
        }
    }
}

fn encode(seq: u32, send_ts: u32, payload: &[u8]) -> Bytes {
    let mut b = BytesMut::with_capacity(MESSAGE_HEADER + payload.len());
    b.put_u32(seq);
    b.put_u32(send_ts);
    b.put_u32(payload.len() as u32);
    b.put_slice(payload);
    b.freeze()
}

/// The sensor messages of one `every` channel waiting for one pilot.
///
/// Bounded, because one slow observer must neither fill the robot's memory nor
/// hold back anybody else. Messages are numbered from 1 for each session, so
/// the pilot can tell that something is missing even before its first arrival.
pub(crate) struct Outbox {
    pub(crate) channel: u8,
    limit: usize,
    queue: Mutex<Queue>,
    ready: Notify,
    overflow: Notify,
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Bytes>,
    /// Bytes waiting and being written.
    bytes: usize,
    writing: bool,
    seq: u32,
    /// The queue was discarded; the stream must go too, since what it was
    /// carrying may be half a message.
    broken: bool,
    /// The pilot refused the stream or left; keep nothing for it, but count.
    dead: bool,
    lost: u32,
}

impl Queue {
    fn count(&self) -> u32 {
        self.lost + self.waiting.len() as u32 + u32::from(self.writing)
    }
}

impl Outbox {
    pub(crate) fn new(channel: u8, max_message: usize) -> Self {
        Self {
            channel,
            limit: MIN_QUEUE_BYTES.max(2 * (max_message + MESSAGE_HEADER)),
            queue: Mutex::default(),
            ready: Notify::new(),
            overflow: Notify::new(),
        }
    }

    /// Queue a message. Returns how many earlier ones were discarded for it.
    pub(crate) fn push(&self, send_ts: u32, payload: &[u8]) -> u32 {
        let mut q = self.queue.lock().unwrap();
        if q.dead {
            q.lost += 1;
            return 0;
        }
        let len = MESSAGE_HEADER + payload.len();
        let mut discarded = 0;
        if q.bytes + len > self.limit {
            discarded = q.count();
            q.waiting.clear();
            q.bytes = 0;
            q.writing = false;
            q.broken = true;
            self.overflow.notify_one();
        }
        q.seq = q.seq.wrapping_add(1);
        let seq = q.seq;
        q.waiting.push_back(encode(seq, send_ts, payload));
        q.bytes += len;
        self.ready.notify_one();
        discarded
    }

    /// Messages never handed to the network.
    pub(crate) fn undelivered(&self) -> u32 {
        self.queue.lock().unwrap().count()
    }

    fn is_broken(&self) -> bool {
        self.queue.lock().unwrap().broken
    }

    /// Write the queue to the pilot until the session ends.
    pub(crate) async fn run(&self, session: &Session) {
        let mut stream: Option<StreamSender> = None;
        loop {
            let next = {
                let mut q = self.queue.lock().unwrap();
                if std::mem::take(&mut q.broken) {
                    stream = None; // dropping it resets it
                }
                let next = q.waiting.pop_front();
                q.writing = next.is_some();
                next
            };
            let Some(message) = next else {
                self.ready.notified().await;
                continue;
            };
            let len = message.len();
            let written = {
                let write = write(session, self.channel, &mut stream, message);
                tokio::pin!(write);
                loop {
                    tokio::select! {
                        r = &mut write => break Some(r),
                        // A stale wake-up is possible; the flag decides.
                        _ = self.overflow.notified() => if self.is_broken() { break None },
                    }
                }
            };
            let mut q = self.queue.lock().unwrap();
            if let Some(Err(StreamClosed)) = written {
                *q = Queue {
                    lost: q.count(),
                    dead: true,
                    ..Queue::default()
                };
                return;
            }
            if !q.broken {
                q.bytes -= len;
                q.writing = false;
            }
        }
    }
}

async fn write(
    session: &Session,
    channel: u8,
    stream: &mut Option<StreamSender>,
    message: Bytes,
) -> Result<(), StreamClosed> {
    if stream.is_none() {
        let mut s = session.open_stream().await?;
        s.write(Bytes::copy_from_slice(&[STREAM_VERSION, channel]))
            .await?;
        *stream = Some(s);
    }
    stream.as_mut().unwrap().write(message).await
}

/// A message read from a stream.
pub(crate) struct Message {
    pub(crate) seq: u32,
    pub(crate) payload: Bytes,
}

/// The channel a stream is for, or `None` for one we cannot read.
pub(crate) async fn read_channel(r: &mut StreamReceiver) -> Option<u8> {
    let mut head = [0u8; 2];
    r.read_exact(&mut head).await.ok()?;
    (head[0] == STREAM_VERSION).then_some(head[1])
}

/// The next whole message. `None` when the stream ended, was reset, or claims
/// a message over `limit`, which is refused before any of it is stored.
pub(crate) async fn read_message<R: AsyncRead + Unpin>(r: &mut R, limit: usize) -> Option<Message> {
    let mut head = [0u8; MESSAGE_HEADER];
    r.read_exact(&mut head).await.ok()?;
    let seq = u32::from_be_bytes(head[0..4].try_into().unwrap());
    let len = u32::from_be_bytes(head[8..12].try_into().unwrap()) as usize;
    if len > limit {
        tracing::warn!(len, limit, "message over the channel's limit refused");
        return None;
    }
    // Grows with what arrives rather than with what was claimed.
    let mut payload = Vec::with_capacity(len.min(64 * 1024));
    let n = r.take(len as u64).read_to_end(&mut payload).await.ok()?;
    (n == len).then(|| Message {
        seq,
        payload: payload.into(),
    })
}

/// The last command seen on each channel of one session, shared by the readers
/// of its streams.
pub(crate) type LastSeen = Arc<tokio::sync::Mutex<std::collections::HashMap<u8, u32>>>;

/// Where `seq` stands against the last one seen: `None` when it is old, else
/// how many were skipped to get to it.
pub(crate) fn skipped(last: u32, seq: u32) -> Option<u32> {
    seq.checked_sub(last)?.checked_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_queue_is_discarded_whole_and_the_new_message_kept() {
        let o = Outbox::new(3, 1024 * 1024);
        let mb = vec![0u8; 1024 * 1024 - MESSAGE_HEADER];
        for _ in 0..4 {
            assert_eq!(o.push(0, &mb), 0);
        }
        assert_eq!(o.push(0, b"newest"), 4);
        assert_eq!(o.undelivered(), 1);
        assert!(o.is_broken());
        let q = o.queue.lock().unwrap();
        // Numbered on, so the pilot sees the jump.
        assert_eq!(&q.waiting[0][..4], 5u32.to_be_bytes());
    }

    #[test]
    fn a_channel_of_huge_messages_holds_two() {
        let o = Outbox::new(3, 16 * 1024 * 1024);
        let huge = vec![0u8; 16 * 1024 * 1024];
        assert_eq!((o.push(0, &huge), o.push(0, &huge)), (0, 0));
        assert_eq!(o.push(0, &huge), 2);
    }

    #[tokio::test]
    async fn a_claimed_size_is_checked_before_it_is_believed() {
        let mut data = encode(1, 0, b"fine").to_vec();
        data.extend([0, 0, 0, 2, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]);
        let mut r = std::io::Cursor::new(data);
        assert_eq!(
            &read_message(&mut r, 100).await.unwrap().payload[..],
            b"fine"
        );
        assert!(read_message(&mut r, 100).await.is_none());
        // And half a message is no message.
        let cut = encode(1, 0, b"cut short").slice(..15);
        assert!(read_message(&mut std::io::Cursor::new(cut), 100)
            .await
            .is_none());
    }

    #[test]
    fn sequence_numbers_tell_old_from_skipped() {
        assert_eq!(skipped(0, 1), Some(0));
        assert_eq!(skipped(0, 3), Some(2));
        assert_eq!(skipped(5, 5), None);
        assert_eq!(skipped(5, 2), None);
    }
}
