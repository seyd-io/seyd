// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! Sockets for one WebRTC session (ADR 0014).
//!
//! WebRTC probes from both ends, so unlike the QUIC socket these need no port
//! mapping and no lifetime beyond the session: one per local address, bound when
//! a pilot asks and closed with the session.

use crate::ifaces::interfaces;
use crate::stun::discover_with_timeout;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::time::Duration;

/// The pilot is waiting for the answer, and a session on the same network does
/// not need the public address at all.
const STUN_TIMEOUT: Duration = Duration::from_millis(500);

/// A bound socket and what is known about reaching it.
#[derive(Debug)]
pub struct IceSocket {
    pub socket: UdpSocket,
    pub local: SocketAddr,
    /// Its address as seen from the internet, when STUN could tell.
    pub public: Option<SocketAddr>,
}

/// Bind one socket on each usable local address, or only on `only`, and ask STUN
/// for the public address of the one that leads to the internet.
pub async fn ice_sockets(only: Option<IpAddr>) -> Vec<IceSocket> {
    let ips = only.map_or_else(interfaces, |ip| vec![ip]);
    let mut out: Vec<IceSocket> = Vec::new();
    for ip in ips {
        let bound = UdpSocket::bind((ip, 0)).and_then(|socket| {
            socket.set_nonblocking(true)?;
            let local = socket.local_addr()?;
            Ok(IceSocket {
                socket,
                local,
                public: None,
            })
        });
        match bound {
            Ok(s) => out.push(s),
            Err(e) => tracing::debug!(%ip, error = %e, "no WebRTC socket on this address"),
        }
    }
    if only.is_none() {
        // Only there: on a network without internet, such as a drone's own
        // Wi-Fi, the query would only run into its timeout.
        let way_out = internet_address();
        if let Some(s) = out.iter_mut().find(|s| Some(s.local.ip()) == way_out) {
            s.public = discover_with_timeout(&s.socket, STUN_TIMEOUT)
                .await
                .reflexive
                .filter(|p| *p != s.local);
        }
    }
    out
}

/// The local IPv4 address packets to the internet leave from. Connecting a UDP
/// socket picks the route and sends nothing.
fn internet_address() -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    s.local_addr().ok().map(|a| a.ip())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_socket_on_the_address_asked_for() {
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let s = ice_sockets(Some(ip)).await;
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].local.ip(), ip);
        assert_ne!(s[0].local.port(), 0);
        assert_eq!(s[0].public, None);
    }
}
