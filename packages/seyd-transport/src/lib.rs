// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! Seyd transport: QUIC on quinn, serving WebTransport (ALPN `h3`) to browser
//! pilots and bare QUIC (ALPN `seyd/2`, `native`) to programs, which open such
//! sessions with a [`Dialer`]. See `docs/adr/0002-quinn.md`.
//!
//! What this crate owns: sockets it is *handed* (never binds its own — STUN and
//! hole-punch probes go out of the same socket QUIC uses), certificates pinned
//! by `serverCertificateHashes`, the accept loop, and a [`Session`] per
//! WebTransport session with datagrams, the pilot-opened control stream, one-way
//! streams in both directions, and path statistics. It knows nothing about chunks, FEC or channels.
//!
//! A [`Session`] is normally a WebTransport session over QUIC. When no direct
//! path connected, the same type can be backed by the cloud relay (`relay`,
//! ADR 0010): the engine is unchanged, and `Session::kind` says which it is. A
//! third kind is WebRTC (`rtc`, ADR 0014), which takes video as whole pictures
//! ([`Session::send_video`]) instead of chunks.
//!
//! Datagram admission is the caller's job through [`Session::send_buffer_space`]
//! and [`Session::send_datagram`]. quinn discards *older* queued datagrams when
//! its buffer is full, which is exactly the torn-frame outcome Seyd forbids, so
//! `send_datagram` refuses with [`SendError::Blocked`] instead of letting that
//! happen.

pub mod cert;
mod endpoint;
mod native;
mod prober;
pub mod relay;
pub mod rtc;
pub mod session;
mod stream;
mod webtransport;

pub use cert::Cert;
pub use endpoint::{Congestion, Endpoint, TransportConfig};
pub use native::{only_browsers, Dialer};
pub use prober::Prober;
pub use session as control;
pub use session::{ControlReader, ControlWriter, PathStats, SendError, Session, SessionKind};
pub use stream::{StreamClosed, StreamReceiver, StreamSender};
