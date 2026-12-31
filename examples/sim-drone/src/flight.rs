// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! The drone: what a visitor may tell it, and how it moves.
//!
//! Strangers fly this one. A command can only become one of the three values of
//! [`Command`], with every number clamped, and nothing in it goes anywhere else.
//! The drone acts on sticks for [`HOLD`] seconds, so it stops by itself when the
//! commands stop coming, and it lands when its driver is gone.

use crate::world::World;
use glam::Vec3;
use serde::Deserialize;

/// How long one stick message lasts. The page repeats them every 100 ms.
pub const HOLD: f64 = 0.4;
/// Silence after which a drone in the air lands. The page speaks once a second.
pub const SILENCE: f64 = 5.0;
/// Without a driver for this long, the next one starts from the pad. Long enough
/// for a phone to change network, or its owner to answer a message.
pub const RESET: f64 = 30.0;
/// A command held up on the way this much longer than others is dropped, ms.
const MAX_LATE_MS: f64 = 1500.0;
const MAX_PAYLOAD: usize = 512;

const SPEED: f32 = 24.0; // m/s at full stick; the page sends 35 %, or 70 % with Shift
const CLIMB: f32 = 11.0;
const TURN: f32 = 1.9; // rad/s
/// Sideways also turns: a visitor who drags on a phone has no other way to.
const BANK_TURN: f32 = 1.1;
const CEILING: f32 = 140.0;
pub const RADIUS: f32 = 430.0;
const HOVER: f32 = 24.0;
/// The drone's centre above the ground when it stands.
const LEGS: f32 = 0.5;
/// How far it keeps from the ground, roofs and the sea while flying.
const CLEARANCE: f32 = 4.0;

/// The four axes in -1..=1.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Sticks {
    pub roll: f32,
    pub pitch: f32,
    pub throttle: f32,
    pub yaw: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command {
    Sticks(Sticks),
    Takeoff,
    Land,
}

#[derive(Deserialize)]
struct Wire {
    roll: Option<f64>,
    pitch: Option<f64>,
    throttle: Option<f64>,
    yaw: Option<f64>,
    takeoff: Option<bool>,
    land: Option<bool>,
    ts: Option<f64>,
}

/// The page's `flight` message, or nothing. Returns the sender's clock too.
pub fn parse(payload: &[u8]) -> Option<(Command, Option<f64>)> {
    if payload.len() > MAX_PAYLOAD || payload.first() != Some(&b'{') {
        return None;
    }
    let w: Wire = serde_json::from_slice(payload).ok()?;
    // Landing wins over everything else in the same message.
    if w.land == Some(true) {
        return Some((Command::Land, w.ts));
    }
    if w.takeoff == Some(true) {
        return Some((Command::Takeoff, w.ts));
    }
    let axes = [w.roll, w.pitch, w.throttle, w.yaw];
    if axes.iter().all(Option::is_none) {
        return None;
    }
    let [roll, pitch, throttle, yaw] =
        axes.map(|v| (v.unwrap_or(0.0).clamp(-100.0, 100.0) / 100.0) as f32);
    let sticks = Sticks {
        roll,
        pitch,
        throttle,
        yaw,
    };
    Some((Command::Sticks(sticks), w.ts))
}

/// Drops commands that arrive out of order or late. A visitor's clock may be
/// wrong by minutes, so a command is compared with the quickest one so far and
/// not with our own time. One per driver.
#[derive(Default)]
pub struct Freshness {
    newest: Option<f64>,
    quickest: Option<f64>,
}

impl Freshness {
    pub fn accept(&mut self, sent_ms: f64, now_ms: f64) -> bool {
        if self.newest.is_some_and(|n| sent_ms < n) {
            return false;
        }
        self.newest = Some(sent_ms);
        let took = now_ms - sent_ms;
        let quickest = self.quickest.map_or(took, |q| q.min(took));
        self.quickest = Some(quickest);
        took - quickest <= MAX_LATE_MS
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    Grounded,
    TakingOff,
    Flying,
    Landing,
}

pub struct Drone {
    pub pos: Vec3,
    pub vel: Vec3,
    /// Heading in radians, clockwise from north (-z).
    pub yaw: f32,
    /// How far it leans to the right and forward, radians.
    pub bank: f32,
    pub nose: f32,
    pub mode: Mode,
    /// The next ring to fly through, and how many rounds are done.
    pub ring: usize,
    pub rounds: u32,
    turn: f32,
    hover: f32,
    sticks: Sticks,
    sticks_until: f64,
    heard: f64,
    driver: bool,
    left: f64,
}

impl Drone {
    pub fn new(world: &World) -> Self {
        let mut d = Drone {
            pos: Vec3::ZERO,
            vel: Vec3::ZERO,
            yaw: 0.0,
            bank: 0.0,
            nose: 0.0,
            mode: Mode::Grounded,
            ring: 0,
            rounds: 0,
            turn: 0.0,
            hover: 0.0,
            sticks: Sticks::default(),
            sticks_until: 0.0,
            heard: 0.0,
            driver: false,
            left: f64::MIN,
        };
        d.reset(world);
        d
    }

    /// Back on the pad.
    pub fn reset(&mut self, world: &World) {
        let (x, z) = (world.pad.x, world.pad.z);
        self.pos = Vec3::new(x, world.floor(x, z) + LEGS, z);
        self.vel = Vec3::ZERO;
        self.yaw = world.pad_heading;
        (self.bank, self.nose, self.turn) = (0.0, 0.0, 0.0);
        self.mode = Mode::Grounded;
        (self.ring, self.rounds) = (0, 0);
        self.release();
    }

    /// Someone took the controls. The drone rises by itself, so that a visitor
    /// sees more than the pad and can fly at once. Someone new starts from the
    /// pad; someone whose connection broke goes on from where it was.
    pub fn driver_joined(&mut self, now: f64, world: &World) {
        // Still flying: the same pilot on a new connection, ahead of the end of the old one.
        if !self.driver && now - self.left > RESET {
            self.reset(world);
        }
        self.driver = true;
        self.heard = now;
        self.release();
        self.takeoff();
    }

    /// Nobody holds the controls: stop, and land.
    pub fn driver_left(&mut self, now: f64) {
        self.driver = false;
        self.left = now;
        self.release();
        self.land();
    }

    pub fn command(&mut self, c: Command, now: f64) {
        if !self.driver {
            return;
        }
        self.heard = now;
        match c {
            Command::Takeoff => self.takeoff(),
            Command::Land => self.land(),
            Command::Sticks(s) => {
                self.sticks = s;
                self.sticks_until = now + HOLD;
            }
        }
    }

    fn release(&mut self) {
        self.sticks = Sticks::default();
        self.sticks_until = 0.0;
    }

    fn takeoff(&mut self) {
        match self.mode {
            Mode::Grounded => {
                self.hover = self.pos.y + HOVER;
                self.mode = Mode::TakingOff;
            }
            Mode::Landing => self.mode = Mode::Flying,
            Mode::TakingOff | Mode::Flying => {}
        }
    }

    fn land(&mut self) {
        if self.mode != Mode::Grounded {
            self.release();
            self.mode = Mode::Landing;
        }
    }

    pub fn step(&mut self, dt: f32, now: f64, world: &World) {
        if now > self.sticks_until {
            self.release();
        }
        if self.driver && now - self.heard > SILENCE && self.mode != Mode::Grounded {
            self.land();
        }
        let s = self.sticks;
        let moving = s != Sticks::default();
        let (mut want, mut turn) = (Vec3::ZERO, 0.0);
        match self.mode {
            Mode::Grounded => {
                self.vel = Vec3::ZERO;
                return;
            }
            Mode::TakingOff => {
                want.y = ((self.hover - self.pos.y) * 1.2).clamp(0.8, 5.0);
                if self.pos.y > self.hover - 0.5
                    || (moving && self.pos.y > self.hover - HOVER + 14.0)
                {
                    self.mode = Mode::Flying;
                }
            }
            Mode::Flying => {
                let (sin, cos) = self.yaw.sin_cos();
                let (ahead, aside) = (s.pitch * SPEED, s.roll * SPEED * 0.6);
                want = Vec3::new(
                    sin * ahead + cos * aside,
                    s.throttle * CLIMB,
                    sin * aside - cos * ahead,
                );
                turn = s.yaw * TURN + s.roll * BANK_TURN;
            }
            Mode::Landing => {
                let (x, z) = (self.pos.x, self.pos.z);
                let gap = if world.level(x, z) { 0.0 } else { CLEARANCE };
                let above = self.pos.y - world.floor(x, z) - gap;
                want.y = -(above * 0.7).clamp(if gap > 0.0 { 0.0 } else { 0.7 }, 6.0);
            }
        }
        let ease = 1.0 - (-dt / 0.35).exp();
        self.vel += (want - self.vel) * ease;
        self.turn += (turn - self.turn) * (1.0 - (-dt / 0.15).exp());
        self.yaw = (self.yaw + self.turn * dt).rem_euclid(std::f32::consts::TAU);
        let (bank, nose) = if self.mode == Mode::Flying {
            (s.roll, s.pitch)
        } else {
            (0.0, 0.0)
        };
        self.bank += (bank * 0.55 - self.bank) * ease;
        self.nose += (nose * 0.3 - self.nose) * ease;
        self.advance(dt, world);
        self.rings(world);
    }

    /// Moves, and keeps out of the ground, the buildings, the sea and the edge.
    fn advance(&mut self, dt: f32, world: &World) {
        let mut next = self.pos + self.vel * dt;
        let out = (next.x * next.x + next.z * next.z).sqrt();
        if out > RADIUS {
            next.x *= RADIUS / out;
            next.z *= RADIUS / out;
        }
        // Something much taller than the drone is a wall; anything lower lifts it.
        if world.floor(next.x, next.z) > next.y + 5.0 {
            (next.x, next.z) = (self.pos.x, self.pos.z);
            (self.vel.x, self.vel.z) = (0.0, 0.0);
        }
        let floor = world.floor(next.x, next.z);
        if self.mode == Mode::Landing && !world.level(next.x, next.z) {
            // Trees, roofs, the sea: wait above them.
            next.y = next.y.max((floor + CLEARANCE).min(self.pos.y));
        } else if self.mode == Mode::Landing {
            if next.y <= floor + LEGS {
                next.y = floor + LEGS;
                self.vel = Vec3::ZERO;
                self.mode = Mode::Grounded;
            }
        } else if self.mode == Mode::Flying {
            let ahead = next + self.vel * 0.7;
            let low = floor.max(world.floor(ahead.x, ahead.z).min(floor + 12.0)) + CLEARANCE;
            if next.y < low {
                next.y = (next.y + 14.0 * dt).min(low).max(floor + LEGS);
                self.vel.y = self.vel.y.max(0.0);
            }
            next.y = next.y.min(CEILING);
        }
        self.pos = next;
    }

    fn rings(&mut self, world: &World) {
        let Some(r) = world.rings.get(self.ring) else {
            return;
        };
        if self.pos.distance(r.pos) < crate::world::RING_RADIUS {
            self.ring += 1;
            if self.ring == world.rings.len() {
                self.ring = 0;
                self.rounds += 1;
            }
        }
    }

    pub fn height(&self, world: &World) -> f32 {
        (self.pos.y - LEGS - world.ground(self.pos.x, self.pos.z).max(0.0)).max(0.0)
    }

    pub fn speed(&self) -> f32 {
        self.vel.length()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sticks(json: &str) -> Sticks {
        match parse(json.as_bytes()) {
            Some((Command::Sticks(s), _)) => s,
            other => panic!("{json}: {other:?}"),
        }
    }

    #[test]
    fn reads_what_the_page_sends() {
        let s = sticks(r#"{"roll":0,"pitch":35,"throttle":-70,"yaw":100,"ts":1}"#);
        assert_eq!((s.roll, s.pitch, s.throttle, s.yaw), (0.0, 0.35, -0.7, 1.0));
        let land = parse(br#"{"land":true,"ts":5}"#);
        assert_eq!(land, Some((Command::Land, Some(5.0))));
        let up = parse(br#"{"takeoff":true}"#);
        assert_eq!(up, Some((Command::Takeoff, None)));
        assert_eq!(
            parse(br#"{"takeoff":true,"land":true,"pitch":9}"#)
                .unwrap()
                .0,
            Command::Land
        );
    }

    #[test]
    fn clamps_every_axis() {
        let s = sticks(r#"{"roll":1e300,"pitch":-5000,"throttle":101,"yaw":-100.5}"#);
        assert_eq!((s.roll, s.pitch, s.throttle, s.yaw), (1.0, -1.0, 1.0, -1.0));
    }

    #[test]
    fn refuses_everything_else() {
        let long = format!(r#"{{"pitch":1,"x":"{}"}}"#, "a".repeat(600));
        for bad in [
            "",
            "{",
            "null",
            "42",
            "[1,2,3,4]",
            "[0,0,0,0,true,false,0]",
            r#""takeoff""#,
            "{}",
            r#"{"takeoff":false}"#,
            r#"{"land":"true"}"#,
            r#"{"land":1}"#,
            r#"{"pitch":"100"}"#,
            r#"{"pitch":1e999}"#,
            r#"{"pitch":NaN}"#,
            r#"{"pitch":{"a":1}}"#,
            r#"{"cmd":"rm -rf /"}"#,
            r#"{"pitch":1}{"land":true}"#,
            long.as_str(),
        ] {
            assert_eq!(parse(bad.as_bytes()), None, "{bad}");
        }
        assert_eq!(parse(&[0xff, 0xfe, 0x00]), None);
        assert_eq!(sticks(r#"{"pitch":10,"path":"/etc/passwd"}"#).pitch, 0.1);
    }

    #[test]
    fn drops_late_and_reordered_commands_whatever_the_senders_clock() {
        for skew in [0.0, 3_600_000.0, -3_600_000.0] {
            let mut f = Freshness::default();
            assert!(f.accept(1000.0 + skew, 1050.0));
            assert!(f.accept(1100.0 + skew, 1400.0));
            assert!(!f.accept(1050.0 + skew, 1410.0), "older than the last");
            assert!(!f.accept(1200.0 + skew, 3000.0), "1.8 s on the way");
            assert!(f.accept(3000.0 + skew, 3060.0));
        }
    }

    struct Flight {
        world: World,
        drone: Drone,
        now: f64,
    }

    impl Flight {
        fn new() -> Self {
            let world = World::new();
            let drone = Drone::new(&world);
            Flight {
                world,
                drone,
                now: 100.0,
            }
        }
        /// Runs for `s` seconds, sending `c` every 100 ms as the page does.
        fn run(&mut self, s: f64, c: Option<Command>) {
            for i in 0..(s * 30.0) as u32 {
                if let (Some(c), 0) = (c, i % 3) {
                    self.drone.command(c, self.now);
                }
                self.now += 1.0 / 30.0;
                self.drone.step(1.0 / 30.0, self.now, &self.world);
                let p = self.drone.pos;
                assert!(p.is_finite() && p.x.hypot(p.z) <= RADIUS + 0.1, "{p}");
                assert!(p.y >= self.world.floor(p.x, p.z) - 5.0 && p.y <= CEILING + 1.0);
            }
        }
        fn airborne() -> Self {
            let mut f = Self::new();
            f.drone.driver_joined(f.now, &f.world);
            f.run(8.0, Some(Command::Sticks(Sticks::default())));
            assert_eq!(f.drone.mode, Mode::Flying);
            f
        }
    }

    const AHEAD: Command = Command::Sticks(Sticks {
        roll: 0.0,
        pitch: 0.7,
        throttle: 0.0,
        yaw: 0.0,
    });

    #[test]
    fn stops_when_the_commands_go_silent() {
        let mut f = Flight::airborne();
        f.run(2.0, Some(AHEAD));
        assert!(f.drone.speed() > 8.0, "{}", f.drone.speed());
        f.run(HOLD + 1.8, None);
        assert!(f.drone.speed() < 0.2, "{}", f.drone.speed());
        assert_eq!(f.drone.mode, Mode::Flying, "still, but in the air");
    }

    #[test]
    fn lands_when_the_driver_is_silent_and_not_while_present() {
        let mut f = Flight::airborne();
        f.run(20.0, Some(Command::Sticks(Sticks::default())));
        assert_eq!(f.drone.mode, Mode::Flying);
        f.run(SILENCE + 0.5, None);
        assert_eq!(f.drone.mode, Mode::Landing);
        f.run(20.0, None);
        assert_eq!(f.drone.mode, Mode::Grounded);
    }

    #[test]
    fn stops_and_lands_when_the_driver_leaves_and_then_obeys_nobody() {
        let mut f = Flight::airborne();
        f.run(2.0, Some(AHEAD));
        f.drone.driver_left(f.now);
        f.run(1.8, Some(AHEAD));
        assert!(f.drone.vel.x.hypot(f.drone.vel.z) < 0.2);
        let there = f.drone.pos;
        f.run(25.0, Some(AHEAD));
        f.run(1.0, Some(Command::Takeoff));
        assert!(f.drone.speed() < 0.05);
        assert!(f.drone.pos.y < there.y);
        assert!(f.drone.pos.with_y(0.0).distance(there.with_y(0.0)) < 0.5);
    }

    #[test]
    fn a_new_driver_starts_from_the_pad_and_a_returning_one_does_not() {
        let mut f = Flight::airborne();
        f.run(4.0, Some(AHEAD));
        let there = f.drone.pos.with_y(0.0);
        for (away, stays) in [(3.0, true), (RESET + 1.0, false)] {
            f.drone.driver_left(f.now);
            f.run(away, None);
            f.drone.driver_joined(f.now, &f.world);
            let moved = f.drone.pos.with_y(0.0).distance(there);
            assert_eq!(moved < 8.0, stays, "{moved}");
        }
        // A new connection that arrives before the old one has ended.
        let mut f = Flight::airborne();
        f.run(RESET + 4.0, Some(AHEAD));
        let there = f.drone.pos;
        f.drone.driver_joined(f.now, &f.world);
        assert_eq!(f.drone.pos, there);
    }

    #[test]
    fn lands_on_open_ground_and_waits_above_anything_else() {
        let world = World::new();
        for (x, z, ground) in [
            (world.pad.x, world.pad.z, true),
            (150.0, 109.0, false),  // the church
            (-300.0, 300.0, false), // the sea
        ] {
            let mut f = Flight::airborne();
            f.drone.pos = Vec3::new(x, 60.0, z);
            f.run(1.0, Some(Command::Land));
            f.run(30.0, None);
            let above = f.drone.pos.y - f.world.floor(x, z);
            if ground {
                assert_eq!(f.drone.mode, Mode::Grounded);
                assert!((above - LEGS).abs() < 0.01, "{above}");
            } else {
                assert_eq!(f.drone.mode, Mode::Landing);
                assert!((above - CLEARANCE).abs() < 0.3, "{above}");
            }
        }
    }

    #[test]
    fn stays_in_its_world_at_full_stick() {
        for k in 0..12 {
            let mut f = Flight::airborne();
            f.drone.yaw = k as f32 * 0.52;
            let full = Sticks {
                pitch: 1.0,
                throttle: if k % 2 == 0 { -1.0 } else { 0.0 },
                ..Default::default()
            };
            f.run(45.0, Some(Command::Sticks(full)));
        }
    }
}
