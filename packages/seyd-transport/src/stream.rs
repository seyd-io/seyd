// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! One-way byte streams beside the datagrams (ADR 0013).
//!
//! They carry what a datagram cannot: messages larger than one packet, and
//! messages that must arrive. Direct sessions use QUIC unidirectional streams,
//! relayed ones frame kind `3`; the engine sees the same two types either way.
//!
//! What crosses here is bytes. Message framing, budgets and size limits belong
//! to the engine.

use crate::relay::{RelayStreamReceiver, RelayStreamSender};
use bytes::Bytes;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, ReadBuf};

/// The stream is gone: the peer stopped reading it, or the session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("stream closed")]
pub struct StreamClosed;

/// Streams a pilot may have open towards the robot at once.
pub(crate) const MAX_INBOUND: usize = 64;

/// Application error code on a reset. The reason is always the same (the
/// sender gave up on the rest), so the value carries no information.
const RESET_CODE: u32 = 0;

pub(crate) enum Tx {
    Quic(quinn::SendStream),
    Relay(RelayStreamSender),
}

/// The sending half of a one-way stream. Dropping it without [`finish`]
/// resets the stream, so half a message can never look like a whole one.
///
/// [`finish`]: StreamSender::finish
pub struct StreamSender {
    tx: Tx,
    done: bool,
}

impl StreamSender {
    pub(crate) fn new(tx: Tx) -> Self {
        Self { tx, done: false }
    }

    /// Hand over bytes. Waits while the path has no room, which is how a
    /// caller learns the link's pace; dropping the future mid-write leaves an
    /// unknown amount written, so follow it with [`reset`](Self::reset).
    pub async fn write(&mut self, data: Bytes) -> Result<(), StreamClosed> {
        match &mut self.tx {
            Tx::Quic(s) => s.write_all(&data).await.map_err(|_| StreamClosed),
            Tx::Relay(s) => s.write(data).await,
        }
    }

    /// No more bytes; the receiver reads to a clean end. Does not wait for
    /// delivery.
    pub fn finish(mut self) {
        self.done = true;
        match &mut self.tx {
            Tx::Quic(s) => {
                let _ = s.finish();
            }
            Tx::Relay(s) => s.finish(),
        }
    }

    /// Abandon the stream: what has not been delivered is not sent again, and
    /// the receiver's next read fails.
    pub fn reset(self) {
        drop(self);
    }
}

impl Drop for StreamSender {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        match &mut self.tx {
            Tx::Quic(s) => {
                let _ = s.reset(RESET_CODE.into());
            }
            Tx::Relay(s) => s.reset(),
        }
    }
}

pub(crate) enum Rx {
    Quic(Box<dyn AsyncRead + Send + Unpin>),
    Relay(RelayStreamReceiver),
}

/// The receiving half of a stream the pilot opened. A clean end of file means
/// the pilot finished it; an error means it was reset or the session ended.
/// Dropping it tells a direct pilot to stop sending.
pub struct StreamReceiver(pub(crate) Rx);

impl AsyncRead for StreamReceiver {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match &mut self.get_mut().0 {
            Rx::Quic(r) => Pin::new(r).poll_read(cx, buf),
            Rx::Relay(r) => Pin::new(r).poll_read(cx, buf),
        }
    }
}
