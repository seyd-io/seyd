// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! Chunks to pictures, with Reed-Solomon recovery per block. The rules are
//! `docs/protocol/chunks.md`, "Receiver rules"; `sdks/js/core/src/reassembler.ts`
//! is the same thing for the browser. No I/O and no clock of its own.

use seyd_wire::seq_delta;
use seyd_wire::v2::{ChunkHeader, FrameMeta};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// A chunk this many frames behind the newest is dropped.
const MAX_REORDER: i16 = 4;
/// Far above what a robot sends, and below what would cost memory or exceed the
/// field of the code.
const MAX_BLOCK: u16 = 128;
const MAX_BLOCKS: u16 = 4096;
const LONGEST_WAIT: Duration = Duration::from_millis(250);

/// A whole picture.
#[derive(Debug)]
pub(crate) struct Picture {
    pub(crate) data: Vec<u8>,
    pub(crate) keyframe: bool,
    pub(crate) capture_ts_us: Option<u64>,
    pub(crate) send_ts: u32,
    /// Pictures before this one are missing, so it may refer to one that never came.
    pub(crate) after_gap: bool,
}

#[derive(Debug)]
pub(crate) enum Out {
    Picture(Picture),
    Lost { frame_id: u16, keyframe: bool },
}

/// What `pilot-stats` reports.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Counters {
    pub(crate) chunks_late: u64,
    pub(crate) chunks_missing: u64,
    pub(crate) frames_clean: u64,
    pub(crate) frames_recovered: u64,
    pub(crate) frames_incomplete: u64,
    pub(crate) frames_timed_out: u64,
    /// Timed out, and then the rest came: unevenness, not loss.
    pub(crate) frames_timed_out_late: u64,
    pub(crate) keyframes_lost: u64,
    pub(crate) keyframes_timed_out: u64,
}

struct Block {
    n: usize,
    chunk_len: usize,
    last_len: usize,
    data: Vec<Option<Vec<u8>>>,
    parity: Vec<Option<Vec<u8>>>,
    have: usize,
    meta: bool,
    done: Option<Vec<u8>>,
}

struct Frame {
    keyframe: bool,
    blocks: HashMap<u16, Block>,
    last_block: Option<u16>,
    send_ts: u32,
    last_seen: Instant,
    due: Instant,
    longest_gap: Duration,
    recovered: bool,
}

pub(crate) struct Reassembler {
    frames: HashMap<u16, Frame>,
    newest: Option<u16>,
    last_out: Option<u16>,
    gaps: VecDeque<Duration>,
    timed_out: VecDeque<(u16, bool)>,
    pub(crate) deadline_delta: Duration,
    pub(crate) deadline_key: Duration,
    pub(crate) counters: Counters,
}

impl Reassembler {
    pub(crate) fn new(deadline_delta: Duration, deadline_key: Duration) -> Self {
        Self {
            frames: HashMap::new(),
            newest: None,
            last_out: None,
            gaps: VecDeque::new(),
            timed_out: VecDeque::new(),
            deadline_delta,
            deadline_key,
            counters: Counters::default(),
        }
    }

    pub(crate) fn push(
        &mut self,
        h: &ChunkHeader,
        payload: &[u8],
        now: Instant,
        out: &mut Vec<Out>,
    ) {
        let id = h.frame_id;
        let chunk_len = usize::from(h.chunk_len);
        if h.n > MAX_BLOCK
            || u16::from(h.k) > MAX_BLOCK
            || h.block_idx >= MAX_BLOCKS
            || h.last_len > h.chunk_len
            || payload.len() > chunk_len
        {
            return;
        }
        if self.newest.map_or(true, |n| seq_delta(id, n) > 0) {
            self.newest = Some(id);
        }
        if seq_delta(self.newest.unwrap_or(id), id) > MAX_REORDER {
            return;
        }
        // Out already, or given up on.
        let passed = self.last_out.is_some_and(|l| seq_delta(id, l) <= 0);
        let given_up = self.timed_out.iter_mut().find(|t| t.0 == id);
        if passed || given_up.is_some() {
            self.counters.chunks_late += 1;
            if let Some((_, late)) = given_up {
                if !std::mem::replace(late, true) {
                    self.counters.frames_timed_out_late += 1;
                }
            }
            return;
        }

        let wait = self.wait(h.keyframe);
        let f = self.frames.entry(id).or_insert_with(|| Frame {
            keyframe: h.keyframe,
            blocks: HashMap::new(),
            last_block: None,
            send_ts: h.send_ts,
            last_seen: now,
            due: now + wait,
            longest_gap: Duration::ZERO,
            recovered: false,
        });
        f.longest_gap = f.longest_gap.max(now - f.last_seen);
        f.last_seen = now;
        // Measures silence, not age: every chunk starts it again.
        f.due = now + wait;
        f.keyframe |= h.keyframe;
        if h.is_end_of_frame() {
            f.last_block = Some(h.block_idx);
        }
        let b = f.blocks.entry(h.block_idx).or_insert_with(|| Block {
            n: usize::from(h.n),
            chunk_len,
            last_len: usize::from(h.last_len),
            data: vec![None; usize::from(h.n)],
            parity: vec![None; usize::from(h.k)],
            have: 0,
            meta: false,
            done: None,
        });
        if b.done.is_some() || payload.len() > b.chunk_len {
            return;
        }
        let i = usize::from(h.chunk_idx);
        let slot = match i.checked_sub(b.n) {
            Some(p) => b.parity.get_mut(p),
            None => b.data.get_mut(i),
        };
        let Some(slot @ None) = slot else { return };
        // Parity was computed over chunks padded with zeroes.
        let mut body = payload.to_vec();
        body.resize(b.chunk_len, 0);
        *slot = Some(body);
        b.have += 1;
        // Any chunk of the block says so: chunk 0 may be the one that was lost.
        b.meta |= h.block_idx == 0 && h.has_frame_meta();
        if b.have < b.n {
            return;
        }
        let whole = b.data.iter().all(Option::is_some);
        if !whole && !seyd_fec::decode(&mut b.data, &b.parity) {
            return;
        }
        f.recovered |= !whole;
        let mut bytes = b.data.drain(..).flatten().collect::<Vec<_>>().concat();
        bytes.truncate((b.n - 1) * b.chunk_len + b.last_len);
        b.parity.clear();
        b.done = Some(bytes);
        self.finish(id, out);
    }

    /// Hand the frame over if every block of it is there.
    fn finish(&mut self, id: u16, out: &mut Vec<Out>) {
        let f = &self.frames[&id];
        let Some(last) = f.last_block else { return };
        let done = |i| f.blocks.get(&i).is_some_and(|b: &Block| b.done.is_some());
        if !(0..=last).all(done) {
            return;
        }
        let mut f = self.frames.remove(&id).expect("looked up above");
        let meta = f.blocks[&0].meta;
        let mut data = Vec::new();
        for i in 0..=last {
            data.append(f.blocks.get_mut(&i).unwrap().done.as_mut().unwrap());
        }
        let mut capture_ts_us = None;
        if meta {
            if let Some((m, _)) = FrameMeta::parse(&data) {
                capture_ts_us = Some(m.capture_ts_us);
                data.drain(..FrameMeta::LEN);
            }
        }
        self.gaps.push_back(f.longest_gap);
        if self.gaps.len() > 200 {
            self.gaps.pop_front();
        }
        match f.recovered {
            true => self.counters.frames_recovered += 1,
            false => self.counters.frames_clean += 1,
        }
        let after_gap = self.last_out.is_some_and(|l| seq_delta(id, l) != 1);
        self.last_out = Some(id);
        // Nothing older can be shown any more.
        let mut old: Vec<u16> = self.frames.keys().copied().collect();
        old.retain(|o| seq_delta(*o, id) < 0);
        old.sort_by_key(|o| seq_delta(*o, id));
        for o in old {
            self.give_up(o, out);
        }
        out.push(Out::Picture(Picture {
            data,
            keyframe: f.keyframe,
            capture_ts_us,
            send_ts: f.send_ts,
            after_gap,
        }));
    }

    /// When `expire` has something to do.
    pub(crate) fn due(&self) -> Option<Instant> {
        self.frames.values().map(|f| f.due).min()
    }

    /// Give up on frames that have been silent for too long.
    pub(crate) fn expire(&mut self, now: Instant, out: &mut Vec<Out>) {
        let mut late: Vec<u16> = self.frames.keys().copied().collect();
        late.retain(|id| self.frames[id].due <= now);
        for id in late {
            self.counters.frames_timed_out += 1;
            self.counters.keyframes_timed_out += u64::from(self.frames[&id].keyframe);
            self.timed_out.push_back((id, false));
            if self.timed_out.len() > 64 {
                self.timed_out.pop_front();
            }
            self.give_up(id, out);
        }
    }

    fn give_up(&mut self, id: u16, out: &mut Vec<Out>) {
        let Some(f) = self.frames.remove(&id) else {
            return;
        };
        for b in f.blocks.values().filter(|b| b.done.is_none()) {
            self.counters.chunks_missing += b.data.iter().filter(|c| c.is_none()).count() as u64;
        }
        self.counters.frames_incomplete += 1;
        self.counters.keyframes_lost += u64::from(f.keyframe);
        out.push(Out::Lost {
            frame_id: id,
            keyframe: f.keyframe,
        });
    }

    /// The profile's deadline is for an even link. On a mobile one the chunks of
    /// a frame arrive spread out, and giving up early turns that into loss. So it
    /// follows the widest gap seen lately. Waiting costs nothing when the next
    /// frame arrives whole, since that ends the wait.
    fn wait(&self, keyframe: bool) -> Duration {
        let base = match keyframe {
            true => self.deadline_key,
            false => self.deadline_delta,
        };
        match self.gaps.iter().max() {
            Some(gap) if self.gaps.len() >= 10 => {
                let wide = *gap * 2 + Duration::from_millis(20);
                wide.min(LONGEST_WAIT).max(base)
            }
            _ => base,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packer::{pack_video, FrameParams};

    fn picture(id: u16, keyframe: bool, len: usize) -> (Vec<u8>, Vec<Vec<u8>>) {
        let data: Vec<u8> = (0..len).map(|i| (i as u16 ^ id) as u8).collect();
        let p = FrameParams {
            channel_id: 1,
            frame_id: id,
            keyframe,
            fec_pct: 25,
            chunk_len: 1000,
            send_ts: 77,
            meta: Some(FrameMeta {
                capture_ts_us: 1_000 + u64::from(id),
                seq_in_gop: 0,
            }),
        };
        let chunks = pack_video(p, &data).chunks;
        (data, chunks.iter().map(|c| c.to_vec()).collect())
    }

    fn new() -> Reassembler {
        Reassembler::new(Duration::from_millis(30), Duration::from_millis(60))
    }

    fn feed(r: &mut Reassembler, chunks: &[Vec<u8>], now: Instant) -> Vec<Out> {
        let mut out = Vec::new();
        for c in chunks {
            let (h, p) = ChunkHeader::parse(c).unwrap();
            r.push(&h, p, now, &mut out);
        }
        out
    }

    #[test]
    fn a_picture_comes_back_as_it_was_also_when_chunks_are_lost_or_out_of_order() {
        let now = Instant::now();
        let mut r = new();
        // Across the wrap of the frame number, and over several blocks.
        for (i, len) in [1, 999, 8_000, 20_123].into_iter().enumerate() {
            let id = 65_534u16.wrapping_add(i as u16);
            let (data, mut chunks) = picture(id, i == 0, len);
            chunks.reverse();
            if len > 8_000 {
                chunks.remove(5);
                chunks.remove(chunks.len() - 3);
            }
            match &feed(&mut r, &chunks, now)[..] {
                [Out::Picture(p)] => {
                    assert_eq!(p.data, data);
                    assert_eq!(p.capture_ts_us, Some(1_000 + u64::from(id)));
                    assert!(!p.after_gap && p.send_ts == 77 && p.keyframe == (i == 0));
                }
                o => panic!("{o:?}"),
            }
        }
        // Backwards, the parity comes first and is used.
        assert_eq!(r.counters.frames_recovered, 4);
    }

    #[test]
    fn a_frame_that_cannot_be_whole_is_reported_once_and_the_next_says_so() {
        let now = Instant::now();
        let mut r = new();
        feed(&mut r, &picture(1, true, 500).1, now);
        assert_eq!(r.counters.frames_clean, 1);
        let torn = picture(2, false, 8_000).1;
        assert!(feed(&mut r, &torn[..3], now).is_empty());
        assert_eq!(r.due(), Some(now + Duration::from_millis(30)));
        let mut out = Vec::new();
        r.expire(now + Duration::from_millis(29), &mut out);
        assert!(out.is_empty());
        r.expire(now + Duration::from_millis(30), &mut out);
        assert!(matches!(
            out[..],
            [Out::Lost {
                frame_id: 2,
                keyframe: false
            }]
        ));
        assert_eq!(r.due(), None);
        // Its chunks come after all: unevenness, and too late.
        assert!(feed(&mut r, &torn[3..], now).is_empty());
        assert_eq!(r.counters.frames_timed_out_late, 1);
        match &feed(&mut r, &picture(3, false, 500).1, now)[..] {
            [Out::Picture(p)] => assert!(p.after_gap),
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn a_newer_whole_frame_ends_the_wait_for_an_older_one() {
        let now = Instant::now();
        let mut r = new();
        feed(&mut r, &picture(1, true, 500).1, now);
        feed(&mut r, &picture(2, true, 8_000).1[..2], now);
        let out = feed(&mut r, &picture(3, false, 500).1, now);
        assert!(matches!(
            out[..],
            [
                Out::Lost {
                    frame_id: 2,
                    keyframe: true
                },
                Out::Picture(_)
            ]
        ));
        assert_eq!(r.counters.keyframes_lost, 1);
    }

    #[test]
    fn headers_that_make_no_sense_are_dropped() {
        let mut r = new();
        let (h, _) = ChunkHeader::parse(&picture(1, true, 3_000).1[0])
            .map(|(h, p)| (h, p.to_vec()))
            .unwrap();
        let mut out = Vec::new();
        let now = Instant::now();
        for bad in [
            ChunkHeader {
                n: 60_000,
                k: 255,
                ..h
            },
            ChunkHeader {
                block_idx: 60_000,
                ..h
            },
            ChunkHeader {
                last_len: h.chunk_len + 1,
                ..h
            },
        ] {
            r.push(&bad, &[0; 10], now, &mut out);
        }
        r.push(&h, &[0; 5_000], now, &mut out); // longer than it says
        assert!(out.is_empty() && r.due().is_none());
    }
}
