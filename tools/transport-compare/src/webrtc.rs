// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! The WebRTC sender: one video track over `str0m`, with resending (RTX),
//! bandwidth estimation and pacing. `str0m` sends no repair data (FEC).

use crate::encoder::{Control, Frame};
use crate::Offer;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use str0m::bwe::{Bitrate, BweKind};
use str0m::change::SdpOffer;
use str0m::format::Codec;
use str0m::media::{MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::rtp::Extension;
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{broadcast, mpsc};

pub async fn run(
    bind: SocketAddr,
    candidate: SocketAddr,
    max_kbps: u32,
    eager: bool,
    control: Arc<Control>,
    frames: broadcast::Sender<Arc<Frame>>,
    mut offers: mpsc::Receiver<Offer>,
) -> anyhow::Result<()> {
    let socket = UdpSocket::bind(bind).await?;
    println!("ready");
    let (offer, reply) = offers.recv().await.expect("an offer");
    let offer: SdpOffer = serde_json::from_str(&offer)?;
    let mut rtc = Rtc::builder()
        .clear_codecs()
        .enable_h264(true)
        .set_extension(9, Extension::PlayoutDelay)
        .enable_bwe(Some(Bitrate::kbps(max_kbps as u64)))
        .build(Instant::now());
    rtc.add_local_candidate(Candidate::host(candidate, "udp")?);
    let answer = rtc.sdp_api().accept_offer(offer)?;
    let _ = reply.send(serde_json::to_string(&answer)?);

    let mut rx = frames.subscribe();
    let mut mid: Option<Mid> = None;
    let mut connected = false;
    let mut first_us = None;
    let mut pending: Option<Arc<Frame>> = None;
    let mut buf = vec![0u8; 2000];
    loop {
        let timeout = loop {
            match rtc.poll_output()? {
                Output::Timeout(t) => break t,
                Output::Transmit(t) => {
                    let _ = socket.send_to(&t.contents, t.destination).await;
                }
                Output::Event(e) => match e {
                    Event::Connected => {
                        connected = true;
                        control.want_key();
                        // Room for the encoder's overshoot, or the estimate can
                        // never be shown to carry the ceiling.
                        rtc.bwe().set_bitrate(
                            Bitrate::kbps(200),
                            Bitrate::kbps(max_kbps as u64 * 5 / 4),
                        );
                    }
                    Event::MediaAdded(m) => mid = Some(m.mid),
                    Event::KeyframeRequest(_) => control.want_key(),
                    Event::EgressBitrateEstimate(BweKind::Twcc { estimate, .. }) => {
                        let kbps = (estimate.as_u64() / 1000) as u32;
                        control.set_kbps((kbps * 9 / 10).min(max_kbps));
                    }
                    _ => {}
                },
            }
        };
        if let (Some(f), Some(mid)) = (pending.take(), mid) {
            let first = *first_us.get_or_insert(f.at_us);
            let Some(w) = rtc.writer(mid) else { continue };
            let pt = w
                .payload_params()
                .find(|p| {
                    p.spec().codec == Codec::H264 && p.spec().format.packetization_mode == Some(1)
                })
                .map(|p| p.pt());
            let Some(pt) = pt else {
                anyhow::bail!("the browser took no H.264")
            };
            // Asks Chrome to show each picture as soon as it is whole, the way cloud
            // gaming does; the page's jitterBufferTarget alone does not get that far.
            let w = if eager {
                w.playout_delay(MediaTime::ZERO, MediaTime::ZERO)
            } else {
                w
            };
            w.write(
                pt,
                Instant::now(),
                MediaTime::from_micros(f.at_us - first),
                f.data.clone(),
            )?;
            continue; // drain what it produced
        }
        let wait = timeout
            .saturating_duration_since(Instant::now())
            .max(Duration::from_micros(100));
        tokio::select! {
            r = socket.recv_from(&mut buf) => {
                let (n, source) = r?;
                let Ok(contents) = buf[..n].try_into() else { continue };
                let input = Input::Receive(Instant::now(), Receive {
                    proto: Protocol::Udp, source, destination: candidate, contents,
                });
                let input = if rtc.accepts(&input) { input } else { Input::Timeout(Instant::now()) };
                rtc.handle_input(input)?;
            }
            f = rx.recv() => {
                // Bring its clock up to date; the frame is written once it is drained.
                rtc.handle_input(Input::Timeout(Instant::now()))?;
                pending = f.ok().filter(|_| connected);
            }
            _ = tokio::time::sleep(wait) => rtc.handle_input(Input::Timeout(Instant::now()))?,
        }
    }
}
