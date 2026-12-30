// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! The WebRTC backend of [`Session`] (ADR 0014).
//!
//! Video travels as an ordinary WebRTC track: the publisher's H.264 is
//! packetised and never re-encoded, and the browser's own loss handling, buffer
//! and decoder take it from there. Everything else is what the relay carries
//! (`relay`), on three data channels the pilot opens:
//!
//! | label | delivery | message |
//! |---|---|---|
//! | `datagrams` | unordered, never resent | one datagram |
//! | `control` | reliable | a segment of the control stream |
//! | `streams` | reliable | a piece of a one-way stream, as relay kind `3` after its kind byte |
//!
//! `str0m` does no I/O of its own. One task per session owns it with the
//! session's sockets.

use crate::relay::{pipes, Ends, Out, Relay};
use crate::session::{SendError, Session};
use bytes::{Bytes, BytesMut};
use std::collections::{HashMap, VecDeque};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use str0m::bwe::{Bitrate, BweKind};
use str0m::change::SdpOffer;
use str0m::channel::ChannelId;
use str0m::format::Codec;
use str0m::media::{MediaTime, Mid, Pt};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, Notify, OwnedSemaphorePermit};

/// How long the two ends get to find a path to each other.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a silent pilot is kept, as QUIC's idle timeout. A browser checks the
/// path every few seconds even when it has nothing to say. ICE alone would take
/// 30 s to give up (measured), with the driver's place taken all that time.
const LOST_PATH: Duration = Duration::from_secs(10);
/// A datagram that fits one packet with room for every header around it. A
/// larger one would be split, and lost whole when either part is.
const MAX_DATAGRAM: usize = 1100;
/// The next piece of a stream waits while more than this is unsent.
const STREAM_BUFFERED: usize = 32 * 1024;
/// Offers are a few kilobytes.
const MAX_OFFER: usize = 64 * 1024;

/// What the robot brings to a session.
pub struct RtcConfig {
    /// Bound sockets, each with its public address when that is known.
    pub sockets: Vec<(UdpSocket, Option<SocketAddr>)>,
    /// The most the video may use; the bandwidth estimate starts there.
    pub max_kbps: u32,
    /// Bytes that may wait to be sent.
    pub send_buffer: usize,
}

struct Picture {
    data: Bytes,
    capture_ts_us: u64,
}

/// The sending side the engine holds.
pub struct RtcBackend {
    pub(crate) pipes: Relay,
    video: mpsc::UnboundedSender<Picture>,
    estimate_kbps: Arc<AtomicU32>,
    keyframe: Arc<Notify>,
    remote: Arc<Mutex<Option<SocketAddr>>>,
}

impl RtcBackend {
    pub(crate) fn send_video(&self, data: Bytes, capture_ts_us: u64) -> Result<(), SendError> {
        let len = data.len();
        self.pipes.reserve(len)?;
        let picture = Picture {
            data,
            capture_ts_us,
        };
        self.video.send(picture).map_err(|_| {
            self.pipes.release(len);
            SendError::Closed
        })
    }

    pub(crate) fn estimate_kbps(&self) -> u32 {
        self.estimate_kbps.load(Ordering::Relaxed)
    }

    pub(crate) async fn keyframe_wanted(&self) {
        self.keyframe.notified().await;
    }

    pub(crate) fn remote_addr(&self) -> Option<SocketAddr> {
        *self.remote.lock().unwrap()
    }
}

/// A session that has been answered and not yet connected.
pub struct Answered {
    rtc: Rtc,
    sockets: Vec<UdpSocket>,
    max_kbps: u32,
    send_buffer: usize,
}

/// Answer a pilot's offer (SDP). The caller has made sure that the cloud
/// announced the session; the token is checked in `hello`, as on every
/// transport, and nothing is sent or obeyed before.
pub fn answer(offer: &str, cfg: RtcConfig) -> anyhow::Result<(String, Answered)> {
    anyhow::ensure!(offer.len() <= MAX_OFFER, "the offer is too large");
    anyhow::ensure!(!cfg.sockets.is_empty(), "no local address to use");
    let mut rtc = Rtc::builder()
        .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
        .clear_codecs()
        .enable_h264(true)
        .enable_bwe(Some(Bitrate::kbps(u64::from(cfg.max_kbps))))
        .set_stats_interval(Some(Duration::from_secs(1)))
        .build(Instant::now());
    let mut sockets = Vec::new();
    for (socket, public) in cfg.sockets {
        let local = socket.local_addr()?;
        rtc.add_local_candidate(Candidate::host(local, "udp")?);
        if let Some(public) = public {
            rtc.add_local_candidate(Candidate::server_reflexive(public, local, "udp")?);
        }
        sockets.push(socket);
    }
    let answer = rtc
        .sdp_api()
        .accept_offer(SdpOffer::from_sdp_string(offer)?)?;
    let answered = Answered {
        rtc,
        sockets,
        max_kbps: cfg.max_kbps,
        send_buffer: cfg.send_buffer,
    };
    Ok((answer.to_sdp_string(), answered))
}

impl Answered {
    /// Find a path to the pilot. Resolves once its data channels are open.
    pub async fn connect(self, id: u64) -> anyhow::Result<Session> {
        let (net_tx, net_rx) = mpsc::channel(1024);
        let mut sockets = HashMap::new();
        let mut readers = tokio::task::JoinSet::new();
        for s in self.sockets {
            let local = s.local_addr()?;
            let s = Arc::new(tokio::net::UdpSocket::from_std(s)?);
            sockets.insert(local, s.clone());
            let tx = net_tx.clone();
            readers.spawn(async move {
                let mut buf = vec![0u8; 2048];
                loop {
                    // An error here is about an earlier packet (an unreachable
                    // port, say), not about the socket.
                    let Ok((n, from)) = s.recv_from(&mut buf).await else {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                        continue;
                    };
                    let data = Bytes::copy_from_slice(&buf[..n]);
                    if tx.send((local, from, data)).await.is_err() {
                        return;
                    }
                }
            });
        }
        let (relay, ends, taken) = pipes(self.send_buffer, MAX_DATAGRAM);
        let (video_tx, video_rx) = mpsc::unbounded_channel();
        let (ready_tx, ready_rx) = oneshot::channel();
        let backend = RtcBackend {
            pipes: relay,
            video: video_tx,
            estimate_kbps: Arc::new(AtomicU32::new(self.max_kbps)),
            keyframe: Arc::new(Notify::new()),
            remote: Arc::default(),
        };
        let pump = Pump {
            rtc: self.rtc,
            sockets,
            net: net_rx,
            ends,
            video: video_rx,
            max_kbps: self.max_kbps,
            estimate_kbps: backend.estimate_kbps.clone(),
            keyframe: backend.keyframe.clone(),
            remote: backend.remote.clone(),
            ready: Some(ready_tx),
            mid: None,
            pt: None,
            channels: Channels::default(),
            unsent: VecDeque::new(),
            control: VecDeque::new(),
            pieces: VecDeque::new(),
            permit: None,
            heard: Instant::now(),
            first_us: None,
        };
        tokio::spawn(async move {
            let _readers = readers; // end with the session
            pump.run(id).await;
        });
        // Dropping `backend` on either failure ends the pump.
        match tokio::time::timeout(CONNECT_TIMEOUT, ready_rx).await {
            Ok(Ok(())) => Ok(Session::from_rtc(id, backend, taken)),
            Ok(Err(_)) => anyhow::bail!("the connection was closed while connecting"),
            Err(_) => anyhow::bail!("no path to the pilot within {CONNECT_TIMEOUT:?}"),
        }
    }
}

#[derive(Default)]
struct Channels {
    datagrams: Option<ChannelId>,
    control: Option<ChannelId>,
    streams: Option<ChannelId>,
}

struct Pump {
    rtc: Rtc,
    sockets: HashMap<SocketAddr, Arc<tokio::net::UdpSocket>>,
    net: mpsc::Receiver<(SocketAddr, SocketAddr, Bytes)>,
    ends: Ends,
    video: mpsc::UnboundedReceiver<Picture>,
    max_kbps: u32,
    estimate_kbps: Arc<AtomicU32>,
    keyframe: Arc<Notify>,
    remote: Arc<Mutex<Option<SocketAddr>>>,
    ready: Option<oneshot::Sender<()>>,
    mid: Option<Mid>,
    pt: Option<Pt>,
    channels: Channels,
    /// Sizes of the pictures written and not yet wholly on the wire. What waits
    /// in the pacer is latency, and admission control has to see it.
    unsent: VecDeque<usize>,
    /// Written in order as soon as the library takes them.
    control: VecDeque<Bytes>,
    pieces: VecDeque<Bytes>,
    permit: Option<OwnedSemaphorePermit>,
    /// When the pilot was last heard.
    heard: Instant,
    /// Capture time of the first picture; the track counts from there.
    first_us: Option<u64>,
}

enum Did {
    Something,
    Stop(String),
}

impl Pump {
    async fn run(mut self, id: u64) {
        let reason = loop {
            match self.turn().await {
                Ok(Did::Something) => {}
                Ok(Did::Stop(reason)) => break reason,
                Err(e) => break format!("{e}"),
            }
        };
        // Say goodbye, so that the browser does not wait for a timeout.
        let _ = self.rtc.close();
        while let Ok(Output::Transmit(t)) = self.rtc.poll_output() {
            self.transmit(&t);
        }
        tracing::info!(session = id, %reason, "webrtc session ended");
        self.ends.finish();
    }

    /// The library must be drained after every single thing it is given, so a
    /// turn is: drain, then give it one.
    async fn turn(&mut self) -> anyhow::Result<Did> {
        let timeout = loop {
            match self.rtc.poll_output()? {
                Output::Timeout(t) => break t,
                Output::Transmit(t) => self.transmit(&t),
                Output::Event(e) => {
                    if let Some(reason) = self.event(e).await {
                        return Ok(Did::Stop(reason));
                    }
                }
            }
        };
        if !self.rtc.is_alive() {
            return Ok(Did::Stop("path lost".into()));
        }
        if self.heard.elapsed() > LOST_PATH {
            return Ok(Did::Stop("path lost".into()));
        }
        if self.write_waiting()? {
            return Ok(Did::Something);
        }

        let mut wait = timeout
            .saturating_duration_since(Instant::now())
            .clamp(Duration::from_micros(100), Duration::from_secs(1));
        if !self.pieces.is_empty() || !self.control.is_empty() || self.permit.is_some() {
            wait = wait.min(Duration::from_millis(5));
        }
        let mut segment = [0u8; 4096];
        tokio::select! {
            biased;
            _ = self.ends.stop.notified() => return Ok(Did::Stop("closed".into())),
            r = self.net.recv() => {
                let Some((local, source, data)) = r else {
                    return Ok(Did::Stop("sockets closed".into()));
                };
                let Ok(contents) = data[..].try_into() else { return Ok(Did::Something) };
                let input = Input::Receive(Instant::now(), Receive {
                    proto: Protocol::Udp, source, destination: local, contents,
                });
                if self.rtc.accepts(&input) {
                    self.heard = Instant::now();
                    self.rtc.handle_input(input)?;
                }
            }
            p = self.video.recv() => {
                let Some(p) = p else { return Ok(Did::Stop("session dropped".into())) };
                self.rtc.handle_input(Input::Timeout(Instant::now()))?;
                self.drain().await?;
                self.write_picture(p)?;
            }
            o = self.ends.out.recv() => {
                match o {
                    Some(Out::Frame(frame, release)) => {
                        // Sent or lost, never late: that is what a datagram is.
                        if let Some(id) = self.channels.datagrams {
                            self.write(id, &frame[1..])?;
                        }
                        self.ends.release(release);
                        self.ends.count(frame.len());
                    }
                    Some(Out::Piece(frame, permit)) => {
                        self.pieces.push_back(frame.slice(1..));
                        if permit.is_some() {
                            self.permit = permit;
                        }
                    }
                    Some(Out::Close(reason)) => return Ok(Did::Stop(reason)),
                    None => return Ok(Did::Stop("session dropped".into())),
                }
            }
            n = self.ends.control_out.read(&mut segment), if self.control.is_empty() => {
                match n {
                    Ok(0) | Err(_) => return Ok(Did::Stop("control writer closed".into())),
                    Ok(n) => self.control.push_back(Bytes::copy_from_slice(&segment[..n])),
                }
            }
            _ = tokio::time::sleep(wait) => {
                self.rtc.handle_input(Input::Timeout(Instant::now()))?;
            }
        }
        Ok(Did::Something)
    }

    async fn drain(&mut self) -> anyhow::Result<()> {
        loop {
            match self.rtc.poll_output()? {
                Output::Timeout(_) => return Ok(()),
                Output::Transmit(t) => self.transmit(&t),
                Output::Event(e) => {
                    self.event(e).await;
                }
            }
        }
    }

    /// One message that was waiting for room. True if something was written.
    fn write_waiting(&mut self) -> anyhow::Result<bool> {
        if let (Some(id), Some(b)) = (self.channels.control, self.control.front().cloned()) {
            if self.write(id, &b)? {
                self.control.pop_front();
                return Ok(true);
            }
        }
        if let (Some(id), Some(b)) = (self.channels.streams, self.pieces.front().cloned()) {
            if self.write(id, &b)? {
                self.pieces.pop_front();
                self.ends.count(b.len());
                return Ok(true);
            }
        }
        if self.permit.is_some() && self.pieces.is_empty() {
            let waiting = self
                .channels
                .streams
                .and_then(|id| self.rtc.channel(id))
                .map_or(0, |mut c| c.buffered_amount());
            if waiting < STREAM_BUFFERED {
                self.permit = None;
            }
        }
        Ok(false)
    }

    fn write(&mut self, id: ChannelId, data: &[u8]) -> anyhow::Result<bool> {
        match self.rtc.channel(id) {
            Some(mut c) => Ok(c.write(true, data)?),
            None => Ok(false),
        }
    }

    fn write_picture(&mut self, p: Picture) -> anyhow::Result<()> {
        let len = p.data.len();
        let written = self.mid.and_then(|mid| self.rtc.writer(mid)).and_then(|w| {
            let pt = w
                .payload_params()
                .find(|p| {
                    p.spec().codec == Codec::H264 && p.spec().format.packetization_mode == Some(1)
                })
                .map(|p| p.pt())?;
            Some((w, pt))
        });
        let Some((writer, pt)) = written else {
            self.ends.release(len); // the browser took no H.264
            return Ok(());
        };
        self.pt = Some(pt);
        let first = self.first_us.unwrap_or(p.capture_ts_us);
        writer.write(
            pt,
            Instant::now(),
            MediaTime::from_micros(p.capture_ts_us.saturating_sub(first)),
            p.data.to_vec(),
        )?;
        self.unsent.push_back(len);
        if self.first_us.replace(first).is_none() {
            // Nothing was sent while the pilot's token was checked, and the
            // estimator takes that for a slow link: it fell to 1.3 of 3 Mbps
            // and needed 15 s to climb back. So it starts with the video.
            let max = u64::from(self.max_kbps);
            self.rtc.bwe().reset(Bitrate::kbps(max));
            // Room for the encoder's overshoot, or the estimate can never be
            // shown to carry the ceiling.
            let most = Bitrate::kbps(max * 5 / 4);
            self.rtc.bwe().set_bitrate(Bitrate::kbps(200), most);
        }
        Ok(())
    }

    fn transmit(&mut self, t: &str0m::net::Transmit) {
        if let Some(s) = self.sockets.get(&t.source) {
            // A full socket buffer is a lost packet, as anywhere else on the way.
            let _ = s.try_send_to(&t.contents, t.destination);
        }
        self.ends.count(t.contents.len());
        // The last packet of a picture carries the marker bit.
        if t.contents.len() > 12 && t.contents[0] >> 6 == 2 {
            let (marker, pt) = (t.contents[1] & 0x80 != 0, t.contents[1] & 0x7f);
            if marker && self.pt.is_some_and(|p| *p == pt) {
                if let Some(len) = self.unsent.pop_front() {
                    self.ends.release(len);
                }
            }
        }
    }

    /// Returns the reason when the event ends the session.
    async fn event(&mut self, e: Event) -> Option<String> {
        match e {
            Event::MediaAdded(m) => self.mid = Some(m.mid),
            Event::KeyframeRequest(_) => self.keyframe.notify_one(),
            Event::EgressBitrateEstimate(BweKind::Twcc { estimate, .. }) => {
                let kbps = (estimate.as_u64() / 1000).min(u64::from(u32::MAX)) as u32;
                if self.first_us.is_some() {
                    self.estimate_kbps.store(kbps.max(1), Ordering::Relaxed);
                }
            }
            Event::ChannelOpen(id, label) => {
                match label.as_str() {
                    "datagrams" => self.channels.datagrams = Some(id),
                    "control" => self.channels.control = Some(id),
                    "streams" => self.channels.streams = Some(id),
                    _ => {}
                }
                let c = &self.channels;
                if c.datagrams.and(c.control).and(c.streams).is_some() {
                    if let Some(tx) = self.ready.take() {
                        let _ = tx.send(());
                    }
                }
            }
            Event::ChannelData(d) => {
                if Some(d.id) == self.channels.datagrams {
                    let _ = self.ends.datagrams.try_send(d.data.into());
                } else if Some(d.id) == self.channels.control {
                    if self.ends.control_in.write_all(&d.data).await.is_err() {
                        return Some("control reader closed".into());
                    }
                } else if Some(d.id) == self.channels.streams {
                    let mut frame = BytesMut::with_capacity(d.data.len() + 1);
                    frame.extend_from_slice(&[crate::relay::KIND_STREAM]);
                    frame.extend_from_slice(&d.data);
                    self.ends.inbound.piece(frame.freeze());
                }
            }
            Event::ChannelClose(id) if Some(id) == self.channels.control => {
                return Some("pilot closed".into());
            }
            Event::Closed => return Some("pilot closed".into()),
            Event::PeerStats(s) => {
                let pair = s.selected_candidate_pair;
                let rtt = pair.as_ref().and_then(|p| p.current_round_trip_time);
                if let Some(rtt) = rtt.or(s.rtt) {
                    self.ends.note_rtt(rtt.as_secs_f64() * 1000.0);
                }
                *self.remote.lock().unwrap() = pair.map(|p| p.remote.addr);
            }
            _ => {}
        }
        None
    }
}

/// A session against a second `str0m` playing the browser, over loopback.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{read_line, write_line, SessionKind};
    use str0m::change::SdpAnswer;
    use str0m::channel::{ChannelConfig, Reliability};
    use str0m::media::{Direction, MediaKind};

    struct Browser {
        rtc: Rtc,
        socket: tokio::net::UdpSocket,
        ids: [ChannelId; 3],
        /// Channel and message, as they arrive.
        got: mpsc::UnboundedSender<(usize, Vec<u8>)>,
        pictures: mpsc::UnboundedSender<Vec<u8>>,
        say: mpsc::UnboundedReceiver<(usize, Vec<u8>)>,
    }

    impl Browser {
        async fn run(mut self) {
            let local = self.socket.local_addr().unwrap();
            let mut buf = vec![0u8; 2048];
            let mut waiting: VecDeque<(usize, Vec<u8>)> = VecDeque::new();
            while self.rtc.is_alive() {
                let until = match self.rtc.poll_output().unwrap() {
                    Output::Timeout(t) => t,
                    Output::Transmit(t) => {
                        let _ = self.socket.send_to(&t.contents, t.destination).await;
                        continue;
                    }
                    Output::Event(Event::ChannelData(d)) => {
                        let n = self.ids.iter().position(|i| *i == d.id).unwrap();
                        let _ = self.got.send((n, d.data));
                        continue;
                    }
                    Output::Event(Event::MediaData(d)) => {
                        let _ = self.pictures.send(d.data.to_vec());
                        continue;
                    }
                    Output::Event(_) => continue,
                };
                if let Some((n, data)) = waiting.front().cloned() {
                    let id = self.ids[n];
                    if let Some(mut c) = self.rtc.channel(id) {
                        if c.write(true, &data).unwrap() {
                            waiting.pop_front();
                            continue;
                        }
                    }
                }
                let wait = until.saturating_duration_since(Instant::now());
                tokio::select! {
                    r = self.socket.recv_from(&mut buf) => {
                        let (n, source) = r.unwrap();
                        let contents = buf[..n].try_into().unwrap();
                        let r = Receive { proto: Protocol::Udp, source, destination: local, contents };
                        self.rtc.handle_input(Input::Receive(Instant::now(), r)).unwrap();
                    }
                    s = self.say.recv() => match s {
                        Some(s) => waiting.push_back(s),
                        None => return, // vanishes without a word
                    },
                    _ = tokio::time::sleep(wait.min(Duration::from_millis(10))) => {
                        self.rtc.handle_input(Input::Timeout(Instant::now())).unwrap();
                    }
                }
            }
        }
    }

    struct Pair {
        session: Session,
        got: mpsc::UnboundedReceiver<(usize, Vec<u8>)>,
        pictures: mpsc::UnboundedReceiver<Vec<u8>>,
        say: mpsc::UnboundedSender<(usize, Vec<u8>)>,
    }

    const DATAGRAMS: usize = 0;
    const CONTROL: usize = 1;
    const STREAMS: usize = 2;

    async fn pair() -> Pair {
        let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut rtc = Rtc::builder()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .build(Instant::now());
        rtc.add_local_candidate(Candidate::host(socket.local_addr().unwrap(), "udp").unwrap());
        let mut api = rtc.sdp_api();
        let ids = ["datagrams", "control", "streams"].map(|label| {
            api.add_channel_with_config(ChannelConfig {
                label: label.into(),
                ordered: label != "datagrams",
                reliability: match label {
                    "datagrams" => Reliability::MaxRetransmits { retransmits: 0 },
                    _ => Reliability::Reliable,
                },
                ..Default::default()
            })
        });
        api.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        let (offer, pending) = api.apply().unwrap();
        let cfg = RtcConfig {
            sockets: vec![(UdpSocket::bind("127.0.0.1:0").unwrap(), None)],
            max_kbps: 3000,
            send_buffer: 256 * 1024,
        };
        cfg.sockets[0].0.set_nonblocking(true).unwrap();
        let (sdp, answered) = answer(&offer.to_sdp_string(), cfg).unwrap();
        let sdp = SdpAnswer::from_sdp_string(&sdp).unwrap();
        rtc.sdp_api().accept_answer(pending, sdp).unwrap();
        let (got_tx, got) = mpsc::unbounded_channel();
        let (pic_tx, pictures) = mpsc::unbounded_channel();
        let (say, say_rx) = mpsc::unbounded_channel();
        let browser = Browser {
            rtc,
            socket,
            ids,
            got: got_tx,
            pictures: pic_tx,
            say: say_rx,
        };
        tokio::spawn(browser.run());
        Pair {
            session: answered.connect(1).await.unwrap(),
            got,
            pictures,
            say,
        }
    }

    async fn soon<T>(f: impl std::future::Future<Output = Option<T>>) -> T {
        let r = tokio::time::timeout(Duration::from_secs(5), f).await;
        r.expect("in time").expect("still open")
    }

    #[tokio::test]
    async fn control_and_datagrams_cross_both_ways() {
        let mut p = pair().await;
        assert_eq!(p.session.kind(), SessionKind::WebRtc);
        p.say.send((CONTROL, b"{\"a\":1}\n".to_vec())).unwrap();
        let (mut r, mut w) = soon(p.session.control()).await;
        assert_eq!(soon(read_line(&mut r)).await, "{\"a\":1}");
        write_line(&mut w, "{\"b\":2}").await.unwrap();
        let mut line = Vec::new();
        while !line.ends_with(b"\n") {
            let (ch, data) = soon(p.got.recv()).await;
            assert_eq!(ch, CONTROL);
            line.extend(data);
        }
        assert_eq!(line, b"{\"b\":2}\n");

        p.session.send_datagram(Bytes::from_static(b"up")).unwrap();
        assert_eq!(soon(p.got.recv()).await, (DATAGRAMS, b"up".to_vec()));
        let mut dg = p.session.take_datagrams().unwrap();
        p.say.send((DATAGRAMS, b"down".to_vec())).unwrap();
        assert_eq!(&soon(dg.recv()).await[..], b"down");
        let large = Bytes::from(vec![0; MAX_DATAGRAM + 1]);
        assert_eq!(p.session.send_datagram(large), Err(SendError::TooLarge));
    }

    #[tokio::test]
    async fn a_stream_arrives_whole_and_waits_for_the_link() {
        let mut p = pair().await;
        let sent: Vec<u8> = (0..1_000_000u32).map(|i| (i % 251) as u8).collect();
        let mut s = p.session.open_stream().await.unwrap();
        let data = Bytes::from(sent.clone());
        let writer = tokio::spawn(async move {
            s.write(data).await.unwrap();
            s.finish();
        });
        let mut whole = Vec::new();
        loop {
            let (ch, piece) = soon(p.got.recv()).await;
            assert_eq!(ch, STREAMS);
            assert_eq!(piece[..4], 1u32.to_be_bytes());
            whole.extend_from_slice(&piece[5..]);
            if piece[4] == 1 {
                break;
            }
        }
        writer.await.unwrap();
        assert!(whole == sent);
    }

    #[tokio::test]
    async fn pictures_arrive_and_leave_the_backlog() {
        let mut p = pair().await;
        // A key picture as Annex B: SPS, PPS and one large slice.
        let mut picture = vec![0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f, 0xda, 0x01, 0x40, 0x16];
        picture.extend([0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, 0, 0, 0, 1, 0x65]);
        picture.extend((0..20_000u32).map(|i| (i % 250 + 3) as u8));
        for n in 0..10u64 {
            let sent = p.session.send_video(picture.clone().into(), n * 33_333);
            sent.unwrap();
            tokio::time::sleep(Duration::from_millis(33)).await;
        }
        let got = soon(p.pictures.recv()).await;
        assert!(got.ends_with(&picture[picture.len() - 20_000..]));
        for _ in 0..100 {
            if p.session.send_buffer_queued() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(p.session.send_buffer_queued(), 0);
        assert!(p.session.stats().estimate_kbps > 0);
    }

    #[tokio::test]
    async fn closing_ends_the_session_at_once() {
        let p = pair().await;
        p.session.close(0, "revoked");
        let gone = tokio::time::timeout(Duration::from_secs(5), p.session.closed());
        gone.await.expect("in time");
        let after = p.session.send_datagram(Bytes::from_static(b"x"));
        assert_eq!(after, Err(SendError::Closed));
    }

    #[tokio::test]
    async fn a_pilot_that_vanishes_is_let_go() {
        let p = pair().await;
        drop(p.say); // says no goodbye
        let since = Instant::now();
        let gone = tokio::time::timeout(Duration::from_secs(40), p.session.closed());
        gone.await.expect("noticed");
        assert!(since.elapsed() < LOST_PATH + Duration::from_secs(3));
    }

    #[tokio::test]
    async fn nonsense_is_not_answered() {
        let cfg = || RtcConfig {
            sockets: vec![(UdpSocket::bind("127.0.0.1:0").unwrap(), None)],
            max_kbps: 3000,
            send_buffer: 1 << 18,
        };
        assert!(answer("v=0", cfg()).is_err());
        assert!(answer(&"x".repeat(MAX_OFFER + 1), cfg()).is_err());
    }
}
