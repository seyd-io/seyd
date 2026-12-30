// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! Messages on one-way streams (ADR 0013): the framing, the bounded queue
//! towards each pilot, the share of the link they may use, and the reader for
//! what a pilot sends.
//!
//! Layout on the wire: `docs/protocol/chunks.md`, "Messages on streams".

use bytes::{BufMut, Bytes, BytesMut};
use seyd_transport::{Session, StreamClosed, StreamReceiver, StreamSender};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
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
    /// Larger than the channel's `max_message_bytes`, or than one datagram
    /// while a pilot is connected that is too old to take more (ADR 0013). The
    /// other pilots got it.
    #[error("a message of {len} bytes is too large for channel {channel}")]
    TooLarge { channel: u8, len: usize },
}

/// Why messages are missing.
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
    /// A command was older than the channel's `max_age_ms` when it arrived, and
    /// was dropped. The pilot is told too.
    TooOld,
}

impl GapReason {
    /// The name used in `seydd`'s events: `skipped`, `overflow`,
    /// `session-ended` or `too-old`.
    pub fn as_str(self) -> &'static str {
        match self {
            GapReason::Skipped => "skipped",
            GapReason::Overflow => "overflow",
            GapReason::SessionEnded => "session-ended",
            GapReason::TooOld => "too-old",
        }
    }
}

/// What messages may use of the link to one pilot, so that video keeps its pace.
///
/// A token bucket, and on top of it the rule that messages wait while video is
/// queued. The rate is the engine's, shared by every session, because the video
/// request it is carved out of is shared too.
pub(crate) struct Budget {
    kbps: Arc<AtomicU32>,
    bucket: tokio::sync::Mutex<Bucket>,
    used: AtomicU64,
}

struct Bucket {
    tokens: f64,
    at: Instant,
}

/// The largest message sent as a datagram to a pilot that reads streams. A
/// direct path takes little more; the relay would take 60 kB in one go, which
/// video would have to wait for.
pub(crate) const MAX_IN_DATAGRAM: usize = 1350;

/// What is written at a time, and so what video may have to wait for.
const PIECE: usize = 4096;
/// Queued bytes that are only bookkeeping (`Session::send_buffer_queued`).
const VIDEO_IDLE: usize = 256;
/// On a link so full that video always queues, messages still crawl.
const MAX_YIELD: Duration = Duration::from_millis(200);

impl Budget {
    pub(crate) fn new(kbps: Arc<AtomicU32>) -> Self {
        Self {
            kbps,
            bucket: tokio::sync::Mutex::new(Bucket {
                tokens: PIECE as f64,
                at: Instant::now(),
            }),
            used: AtomicU64::new(0),
        }
    }

    /// Bytes used since the last call.
    pub(crate) fn take_used(&self) -> u64 {
        self.used.swap(0, Ordering::Relaxed)
    }

    /// Wait until `n` bytes, at most a piece, may go. Channels take turns: the
    /// lock is first come, first served.
    async fn spend(&self, session: &Session, n: usize) {
        let mut b = self.bucket.lock().await;
        loop {
            let rate = f64::from(self.kbps.load(Ordering::Relaxed).max(1)) * 125.0; // bytes/s
            let now = Instant::now();
            let burst = (rate / 4.0).max(PIECE as f64);
            b.tokens = (b.tokens + now.duration_since(b.at).as_secs_f64() * rate).min(burst);
            b.at = now;
            if b.tokens >= n as f64 {
                b.tokens -= n as f64;
                break;
            }
            let wait = (n as f64 - b.tokens) / rate;
            tokio::time::sleep(Duration::from_secs_f64(wait.clamp(0.001, 0.25))).await;
        }
        let since = Instant::now();
        while session.send_buffer_queued() > VIDEO_IDLE && since.elapsed() < MAX_YIELD {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        self.used.fetch_add(n as u64, Ordering::Relaxed);
    }

    async fn write(
        &self,
        session: &Session,
        stream: &mut StreamSender,
        mut data: Bytes,
    ) -> Result<(), StreamClosed> {
        while !data.is_empty() {
            let piece = data.split_to(data.len().min(PIECE));
            self.spend(session, piece.len()).await;
            stream.write(piece).await?;
        }
        Ok(())
    }
}

/// A `latest` sensor channel towards one pilot, for messages too large for a
/// datagram. Holds the newest one only.
///
/// The one being sent is allowed to finish. Resetting it for every newer one
/// would mean that a channel producing faster than its share, which a laser
/// scanner easily does, never delivered anything.
pub(crate) struct Slot {
    channel: u8,
    state: Mutex<SlotState>,
    ready: Notify,
    superseded: Notify,
}

#[derive(Default)]
struct SlotState {
    waiting: Option<Bytes>,
    /// What is being sent is older than a datagram that has gone already.
    stale: bool,
}

impl Slot {
    pub(crate) fn new(channel: u8) -> Self {
        Self {
            channel,
            state: Mutex::default(),
            ready: Notify::new(),
            superseded: Notify::new(),
        }
    }

    pub(crate) fn put(&self, seq: u32, send_ts: u32, payload: &[u8]) {
        self.state.lock().unwrap().waiting = Some(encode(seq, send_ts, payload));
        self.ready.notify_one();
    }

    /// A newer message went as a datagram; the pilot would drop anything older.
    pub(crate) fn supersede(&self) {
        let mut s = self.state.lock().unwrap();
        s.waiting = None;
        s.stale = true;
        self.superseded.notify_one();
    }

    pub(crate) async fn run(&self, session: &Session, budget: &Budget) {
        loop {
            let next = {
                let mut s = self.state.lock().unwrap();
                s.stale = false;
                s.waiting.take()
            };
            let Some(message) = next else {
                self.ready.notified().await;
                continue;
            };
            let Ok(mut stream) = session.open_stream().await else {
                return; // the session is over
            };
            let head = Bytes::copy_from_slice(&[STREAM_VERSION, self.channel]);
            let write = async move {
                stream.write(head).await?;
                budget.write(session, &mut stream, message).await?;
                stream.finish(); // dropped before this, it is reset
                Ok::<_, StreamClosed>(())
            };
            tokio::pin!(write);
            loop {
                tokio::select! {
                    // Refused or sent, the next message gets its own stream.
                    _ = &mut write => break,
                    _ = self.superseded.notified() => {
                        if self.state.lock().unwrap().stale { break }
                    }
                }
            }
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
    pub(crate) async fn run(&self, session: &Session, budget: &Budget) {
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
                let write = write(session, budget, self.channel, &mut stream, message);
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
    budget: &Budget,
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
    budget
        .write(session, stream.as_mut().unwrap(), message)
        .await
}

/// How old a command is, by the pilot's own clock.
///
/// The agent never learns the offset between the clocks, only how far behind
/// its own the pilot's reads when a `ping` arrives: the offset plus the trip.
/// The least of the last few is the trip at its fastest, so an age is measured
/// from there. After a stall the pings held up arrive in a burst behind the
/// ones from before it, which is why the last one is not enough. A pilot whose
/// clock stopped, a laptop that slept, is right again after as many pings.
#[derive(Default)]
pub(crate) struct PilotClock {
    behind: Mutex<VecDeque<i64>>,
}

/// One a second.
const PINGS_KEPT: usize = 5;

impl PilotClock {
    pub(crate) fn ping(&self, t1: u64, now_us: u64) {
        let mut b = self.behind.lock().unwrap();
        b.push_back(now_us.wrapping_sub(t1) as i64);
        if b.len() > PINGS_KEPT {
            b.pop_front();
        }
    }

    /// Milliseconds since `send_ts`, beyond an ordinary trip. `None` before the
    /// first ping.
    pub(crate) fn age_ms(&self, send_ts: u32, now_us: u64) -> Option<u32> {
        let behind = *self.behind.lock().unwrap().iter().min()?;
        let pilot_now = now_us.wrapping_sub(behind as u64) as u32;
        let age_us = pilot_now.wrapping_sub(send_ts) as i32;
        Some(age_us.max(0) as u32 / 1000)
    }
}

/// A message read from a stream.
pub(crate) struct Message {
    pub(crate) seq: u32,
    pub(crate) send_ts: u32,
    /// When it started to arrive. A large one is not old for being large.
    pub(crate) begun: Instant,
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
    let begun = Instant::now();
    let seq = u32::from_be_bytes(head[0..4].try_into().unwrap());
    let send_ts = u32::from_be_bytes(head[4..8].try_into().unwrap());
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
        send_ts,
        begun,
        payload: payload.into(),
    })
}

/// The last command seen on each channel of one session, shared by the readers
/// of its streams.
pub(crate) type LastSeen = Arc<tokio::sync::Mutex<std::collections::HashMap<u8, u32>>>;

/// Whether `seq` is newer than the last one seen on a `latest` channel. Only 16
/// bits count there, because that is what a datagram carries.
pub(crate) fn newer(last: Option<u32>, seq: u32) -> bool {
    last.map_or(true, |l| (seq as u16).wrapping_sub(l as u16) as i16 > 0)
}

/// Where `seq` stands against the last one seen: `None` when it is old, else
/// how many were skipped to get to it.
pub(crate) fn skipped(last: u32, seq: u32) -> Option<u32> {
    seq.checked_sub(last)?.checked_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn age_is_counted_from_the_fastest_recent_ping() {
        const S: u64 = 1_000_000;
        // The pilot's clock is 100 s ahead of ours and near its 32-bit wrap.
        let ahead = (1u64 << 32) - 3 * S;
        let c = PilotClock::default();
        assert_eq!(c.age_ms(0, S), None);
        for (i, trip) in [40_000, 20_000, 90_000].into_iter().enumerate() {
            let sent = i as u64 * S;
            c.ping(ahead + sent, sent + trip);
        }
        let age = |sent: u64, now: u64| c.age_ms((ahead + sent) as u32, now);
        assert_eq!(age(2 * S, 2 * S + 20_000), Some(0));
        assert_eq!(age(2 * S, 2 * S + 10_000), Some(0)); // faster than any ping
        assert_eq!(age(2 * S, 7 * S + 20_000), Some(5000)); // across the wrap
                                                            // A stall: the pings of 3..=6 s all arrive at 6.5 s. The one from just
                                                            // before the end keeps the error below a second.
        for sent in 3..=6u64 {
            c.ping(ahead + sent * S, 6 * S + S / 2);
        }
        let old = age(2 * S, 6 * S + S / 2).unwrap();
        assert!((4000..=4500).contains(&old), "{old}");
        // The laptop slept 60 s, its clock with it.
        for i in 7..12u64 {
            c.ping(ahead + i * S, (i + 60) * S + 20_000);
        }
        assert_eq!(age(12 * S, 72 * S + 20_000), Some(0));
    }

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
        assert!(newer(None, 0) && newer(Some(65_535), 65_536) && newer(Some(65_535), 0));
        assert!(!newer(Some(7), 7) && !newer(Some(0), 65_535));
    }
}
