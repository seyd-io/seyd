// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! Sessions between two programs (ADR 0019): ALPN `seyd/2` on the same port as
//! WebTransport, without HTTP/3 in between. Datagrams are bare, the pilot opens
//! one bidirectional stream for control, and one-way streams carry messages.
//!
//! Both ends are a [`Session`], so everything above sees what it sees from a
//! browser's session.

use crate::endpoint::{install_crypto_provider, TransportConfig};
use crate::session::{ControlReader, ControlWriter, Session};
use crate::stream::{Rx, StreamReceiver, MAX_INBOUND};
use bytes::Bytes;
use quinn::crypto::rustls::{HandshakeData, QuicClientConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

pub const ALPN: &[u8] = b"seyd/2";

/// Whether the other end of a finished handshake is a program and not a browser.
pub(crate) fn is_native(conn: &quinn::Connection) -> bool {
    conn.handshake_data()
        .and_then(|d| d.downcast::<HandshakeData>().ok())
        .is_some_and(|d| d.protocol.as_deref() == Some(ALPN))
}

/// The robot's end of a session a program opened.
pub(crate) fn accept(conn: quinn::Connection, id: u64, send_buffer: usize) -> Session {
    let (tx, control) = oneshot::channel();
    let c = conn.clone();
    tokio::spawn(async move {
        if let Ok((w, r)) = c.accept_bi().await {
            let _ = tx.send(halves(w, r));
        }
    });
    session(conn, id, send_buffer, control)
}

fn halves(w: quinn::SendStream, r: quinn::RecvStream) -> (ControlReader, ControlWriter) {
    (tokio::io::BufReader::new(Box::new(r)), Box::new(w))
}

fn session(
    conn: quinn::Connection,
    id: u64,
    send_buffer: usize,
    control: oneshot::Receiver<(ControlReader, ControlWriter)>,
) -> Session {
    let (dg_tx, dg_rx) = mpsc::channel::<Bytes>(1024);
    let (st_tx, st_rx) = mpsc::channel::<StreamReceiver>(MAX_INBOUND);
    let c = conn.clone();
    tokio::spawn(async move {
        while let Ok(d) = c.read_datagram().await {
            let _ = dg_tx.try_send(d); // the receiver is slow: as good as lost
        }
    });
    let c = conn.clone();
    tokio::spawn(async move {
        while let Ok(s) = c.accept_uni().await {
            // Dropping a stream tells the other end to stop sending.
            let _ = st_tx.try_send(StreamReceiver(Rx::Quic(Box::new(s))));
        }
    });
    Session::native(id, conn, dg_rx, control, st_rx, send_buffer)
}

/// Opens sessions to a robot, from one socket per address family.
pub struct Dialer {
    v4: Option<quinn::Endpoint>,
    v6: Option<quinn::Endpoint>,
    config: quinn::ClientConfig,
    send_buffer: usize,
}

impl Dialer {
    /// `fingerprints` are the SHA-256 hashes, in hex, of the certificates the
    /// robot announced. Nothing else is accepted, and no authority is asked.
    pub fn new(fingerprints: &[String], cfg: &TransportConfig) -> anyhow::Result<Self> {
        install_crypto_provider();
        let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned(
            fingerprints
                .iter()
                .filter_map(|f| hex::decode(f).ok())
                .collect(),
        )))
        .with_no_client_auth();
        tls.alpn_protocols = vec![ALPN.to_vec()];
        let mut config = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
        let mut transport = quinn::TransportConfig::default();
        transport
            .max_idle_timeout(Some(cfg.max_idle.try_into()?))
            .keep_alive_interval(Some(cfg.keep_alive))
            .datagram_send_buffer_size(cfg.datagram_send_buffer)
            .datagram_receive_buffer_size(Some(cfg.datagram_receive_buffer))
            .initial_mtu(cfg.initial_mtu)
            .max_concurrent_bidi_streams(0u32.into())
            .max_concurrent_uni_streams((MAX_INBOUND as u32).into());
        config.transport_config(Arc::new(transport));
        let bind = |a: SocketAddr| quinn::Endpoint::client(a).ok();
        let v4 = bind((Ipv4Addr::UNSPECIFIED, 0).into());
        let v6 = bind((Ipv6Addr::UNSPECIFIED, 0).into());
        anyhow::ensure!(
            v4.is_some() || v6.is_some(),
            "no UDP socket could be opened"
        );
        Ok(Self {
            v4,
            v6,
            config,
            send_buffer: cfg.datagram_send_buffer,
        })
    }

    /// Connect to one address. Waits for the handshake.
    pub async fn dial(&self, id: u64, addr: SocketAddr) -> anyhow::Result<Session> {
        let endpoint = if addr.is_ipv6() { &self.v6 } else { &self.v4 };
        let endpoint = endpoint
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no socket for {addr}"))?;
        // The name is not checked; the fingerprint is.
        let conn = endpoint
            .connect_with(self.config.clone(), addr, "seyd")?
            .await?;
        let (w, r) = conn.open_bi().await?;
        let (tx, control) = oneshot::channel();
        let _ = tx.send(halves(w, r));
        Ok(session(conn, id, self.send_buffer, control))
    }
}

/// Whether `dial` failed because the robot is there and does not speak
/// `seyd/2`, as versions before ADR 0019 do not.
pub fn only_browsers(e: &anyhow::Error) -> bool {
    // TLS alert 120, no_application_protocol (RFC 7301).
    let refused = quinn::TransportErrorCode::crypto(120);
    match e.downcast_ref::<quinn::ConnectionError>() {
        Some(quinn::ConnectionError::ConnectionClosed(c)) => c.error_code == refused,
        Some(quinn::ConnectionError::TransportError(t)) => t.code == refused,
        _ => false,
    }
}

/// Accepts the certificates whose hashes came with the offer, as a browser does
/// with `serverCertificateHashes`.
#[derive(Debug)]
struct Pinned(Vec<Vec<u8>>);

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let hash = Sha256::digest(cert.as_ref());
        if self.0.iter().any(|f| f[..] == hash[..]) {
            return Ok(ServerCertVerified::assertion());
        }
        Err(rustls::Error::InvalidCertificate(
            rustls::CertificateError::ApplicationVerificationFailure,
        ))
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.3 only".into()))
    }

    // The certificate is public, so the hash alone proves nothing: this is what
    // shows that the other end holds its key.
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{control, Cert, Endpoint, SessionKind};
    use tokio::io::AsyncReadExt;

    fn robot() -> (Endpoint, Cert, SocketAddr) {
        let cert = Cert::generate(&[]).unwrap();
        let sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let e = Endpoint::bind(vec![sock], &cert, TransportConfig::default()).unwrap();
        let addr = e.local_addrs()[0];
        (e, cert, addr)
    }

    #[tokio::test]
    async fn two_programs_exchange_control_datagrams_and_streams() {
        let (e, cert, addr) = robot();
        let d = Dialer::new(&[cert.fingerprint_hex()], &TransportConfig::default()).unwrap();
        let pilot = d.dial(7, addr).await.unwrap();
        let (mut pr, mut pw) = pilot.control().await.unwrap();
        control::write_line(&mut pw, "hello").await.unwrap();
        let robot = e.accept().await.unwrap();
        assert_eq!(robot.kind(), SessionKind::Direct);
        let (mut rr, mut rw) = robot.control().await.unwrap();
        assert_eq!(control::read_line(&mut rr).await.unwrap(), "hello");
        control::write_line(&mut rw, "welcome").await.unwrap();
        assert_eq!(control::read_line(&mut pr).await.unwrap(), "welcome");
        for (from, to) in [(&robot, &pilot), (&pilot, &robot)] {
            from.send_datagram(Bytes::from_static(b"chunk")).unwrap();
            let mut dg = to.take_datagrams().unwrap();
            assert_eq!(&dg.recv().await.unwrap()[..], b"chunk");
            let mut s = from.open_stream().await.unwrap();
            s.write(Bytes::from_static(b"message")).await.unwrap();
            s.finish();
            let mut got = Vec::new();
            let mut streams = to.take_streams().unwrap();
            let mut s = streams.recv().await.unwrap();
            s.read_to_end(&mut got).await.unwrap();
            assert_eq!(got, b"message"); // no WebTransport header in front
        }
    }

    #[tokio::test]
    async fn another_certificate_is_refused() {
        let (_e, _, addr) = robot();
        let other = Cert::generate(&[]).unwrap().fingerprint_hex();
        let d = Dialer::new(&[other], &TransportConfig::default()).unwrap();
        assert!(d.dial(1, addr).await.is_err());
    }
}
