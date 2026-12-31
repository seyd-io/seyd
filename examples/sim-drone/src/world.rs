// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! The world: an island made from numbers, the same at every start. One grid of
//! heights serves both the picture and the drone, so what looks solid is.

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec2, Vec3};
use std::f32::consts::{PI, TAU};

pub const RING_RADIUS: f32 = 8.0;
/// The height grid covers -HALF..HALF in both directions.
const HALF: f32 = 480.0;
const CELL: f32 = 4.0;
const N: usize = (2.0 * HALF / CELL) as usize + 1;

/// What the shader does with a surface.
pub const LIT: f32 = 0.0;
pub const WATER: f32 = 1.0;
pub const GLOW: f32 = 2.0;
pub const CLOUD: f32 = 3.0;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub color: [f32; 3],
    pub kind: f32,
}

#[derive(Clone, Copy)]
pub struct Ring {
    pub pos: Vec3,
    pub yaw: f32,
}

/// Something that moves: a mesh, where it is now, and a tint.
pub struct Moving {
    pub mesh: usize,
    pub at: Mat4,
    pub tint: Vec3,
}

pub struct World {
    pub pad: Vec3,
    pub pad_heading: f32,
    pub rings: Vec<Ring>,
    ground: Vec<f32>,
    /// The top of whatever stands on the ground.
    tops: Vec<f32>,
    /// The first is the island and the sea; the rest are [`Moving::mesh`].
    pub meshes: Vec<Vec<Vertex>>,
}

const ROTOR: usize = 1;
const SAILBOAT: usize = 2;
const TRAWLER: usize = 3;
const RING: usize = 4;
const PUFF: usize = 5;
const BIRD: usize = 6;

const TURBINES: [Vec2; 5] = [
    Vec2::new(-150.0, 345.0),
    Vec2::new(-75.0, 372.0),
    Vec2::new(5.0, 385.0),
    Vec2::new(85.0, 382.0),
    Vec2::new(165.0, 365.0),
];
const HUB: f32 = 48.0;
const LIGHTHOUSE: Vec2 = Vec2::new(292.0, 96.0);
const VILLAGE: Vec2 = Vec2::new(150.0, 118.0);
const PAD: Vec2 = Vec2::new(34.0, 196.0);

// ── numbers ──────────────────────────────────────────────────────────────

fn hash(x: i32, z: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (z as u32).wrapping_mul(0x85EB_CA77);
    h = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D);
    h = (h ^ (h >> 12)).wrapping_mul(0x297A_2D39);
    (h ^ (h >> 15)) as f32 / u32::MAX as f32
}

fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Smooth noise in 0..1 with features about 1 wide.
fn noise(p: Vec2) -> f32 {
    let (i, f) = (p.floor(), p - p.floor());
    let u = f * f * (Vec2::splat(3.0) - 2.0 * f);
    let (x, z) = (i.x as i32, i.y as i32);
    let near = mix(hash(x, z), hash(x + 1, z), u.x);
    let far = mix(hash(x, z + 1), hash(x + 1, z + 1), u.x);
    mix(near, far, u.y)
}

fn fractal(p: Vec2) -> f32 {
    let (mut sum, mut size, mut at) = (0.0, 0.5, p);
    for _ in 0..5 {
        sum += size * noise(at);
        size *= 0.5;
        at = at * 2.03 + Vec2::new(17.0, 9.2);
    }
    sum
}

fn shape(p: Vec2) -> f32 {
    let warp = Vec2::new(fractal(p / 90.0), fractal(p / 90.0 + Vec2::splat(40.0))) - 0.5;
    let out = (p / Vec2::new(300.0, 262.0)).length() + warp.x * 0.45;
    let mut h = mix(-16.0, 7.0, smooth(1.12, 0.78, out));
    h += smooth(0.95, 0.5, out) * fractal(p / 70.0) * 16.0;
    // Two mountains with ridges.
    for (at, tall, wide) in [
        (Vec2::new(-95.0, -70.0), 128.0, 82.0),
        (Vec2::new(60.0, -135.0), 72.0, 62.0),
    ] {
        let d = (p + warp * 60.0).distance(at) / wide;
        let ridge = 1.0 - (2.0 * fractal(p / 58.0 + at) - 1.0).abs();
        h += tall * (-d * d).exp() * (0.45 + 0.62 * ridge);
    }
    // Level ground where something is built.
    for (at, r, level) in [
        (PAD, 13.0, 7.0),
        (VILLAGE, 46.0, 6.5),
        (LIGHTHOUSE, 14.0, 13.0),
    ] {
        h = mix(h, level, smooth(r * 2.3, r, p.distance(at)));
    }
    h
}

// ── shapes ───────────────────────────────────────────────────────────────

struct Mesh(Vec<Vertex>);

impl Mesh {
    fn tri(&mut self, [a, b, c]: [Vec3; 3], color: Vec3, kind: f32) {
        let normal = (b - a).cross(c - a).normalize_or_zero().to_array();
        for p in [a, b, c] {
            self.0.push(Vertex {
                pos: p.to_array(),
                normal,
                color: color.to_array(),
                kind,
            });
        }
    }
    /// Corners counter-clockwise seen from outside.
    fn quad(&mut self, [a, b, c, d]: [Vec3; 4], color: Vec3, kind: f32) {
        self.tri([a, b, c], color, kind);
        self.tri([a, c, d], color, kind);
    }
    /// A box standing on `base`, turned by `yaw`.
    fn cuboid(&mut self, base: Vec3, size: Vec3, yaw: f32, color: Vec3) {
        let (s, c) = yaw.sin_cos();
        let at = |x: f32, y: f32, z: f32| {
            let (x, z) = (x * size.x / 2.0, z * size.z / 2.0);
            base + Vec3::new(c * x + s * z, y * size.y, c * z - s * x)
        };
        let p = [(-1.0, 1.0), (1.0, 1.0), (1.0, -1.0), (-1.0, -1.0)];
        for i in 0..4 {
            let ((ax, az), (bx, bz)) = (p[i], p[(i + 1) % 4]);
            let side = [
                at(ax, 0.0, az),
                at(bx, 0.0, bz),
                at(bx, 1.0, bz),
                at(ax, 1.0, az),
            ];
            self.quad(side, color, LIT);
        }
        self.quad(p.map(|(x, z)| at(x, 1.0, z)), color, LIT);
    }
    /// A cylinder or a cone between two circles.
    fn tube(&mut self, base: Vec3, h: f32, (r0, r1): (f32, f32), sides: u32, color: Vec3) {
        let at = |i: u32, r: f32, y: f32| {
            let a = i as f32 / sides as f32 * TAU;
            base + Vec3::new(a.sin() * r, y, a.cos() * r)
        };
        for i in 0..sides {
            let side = [
                at(i, r0, 0.0),
                at(i + 1, r0, 0.0),
                at(i + 1, r1, h),
                at(i, r1, h),
            ];
            self.quad(side, color, LIT);
            if r1 > 0.0 {
                self.tri(
                    [at(i, r1, h), at(i + 1, r1, h), base + Vec3::Y * h],
                    color,
                    LIT,
                );
            }
        }
    }
    fn house(&mut self, base: Vec3, size: Vec3, yaw: f32, wall: Vec3, roof: Vec3) {
        self.cuboid(base - Vec3::Y * 1.5, size + Vec3::Y * 1.5, yaw, wall);
        let (s, c) = yaw.sin_cos();
        let (w, d, rise) = (size.x / 2.0 + 0.5, size.z / 2.0 + 0.6, size.x * 0.42);
        let at =
            |x: f32, y: f32, z: f32| base + Vec3::new(c * x + s * z, size.y + y, c * z - s * x);
        let ridge = [at(0.0, rise, d), at(0.0, rise, -d)];
        self.quad(
            [at(w, -0.3, d), at(w, -0.3, -d), ridge[1], ridge[0]],
            roof,
            LIT,
        );
        self.quad(
            [at(-w, -0.3, -d), at(-w, -0.3, d), ridge[0], ridge[1]],
            roof,
            LIT,
        );
        self.tri([at(-w, -0.3, d), at(w, -0.3, d), ridge[0]], wall, LIT);
        self.tri([at(w, -0.3, -d), at(-w, -0.3, -d), ridge[1]], wall, LIT);
        // Windows and a door, a hand's breadth outside the wall.
        let glass = blend(NIGHT, LIVE, 0.25);
        let (fx, fz) = (size.x / 2.0 + 0.04, size.z / 2.0 + 0.04);
        let low = |x: f32, y: f32, z: f32| at(x, y - size.y, z);
        // Somebody is at home behind most of them.
        let pane = |i: i32| {
            if hash(base.x as i32 * 5 + i, base.z as i32) < 0.6 {
                (SAND * 2.2, GLOW)
            } else {
                (glass, LIT)
            }
        };
        for side in [1.0f32, -1.0] {
            for x in [-0.25f32, 0.25] {
                let (l, r) = (x * size.x - 0.6 * side, x * size.x + 0.6 * side);
                let z = fz * side;
                let q = [
                    low(l, 1.2, z),
                    low(r, 1.2, z),
                    low(r, 2.6, z),
                    low(l, 2.6, z),
                ];
                let (color, kind) = pane((x * 8.0 + side) as i32);
                self.quad(q, color, kind);
            }
            for z in [-0.28f32, 0.0, 0.28] {
                let (l, r) = (z * size.z + 0.6 * side, z * size.z - 0.6 * side);
                let x = fx * side;
                let q = [
                    low(x, 1.2, l),
                    low(x, 1.2, r),
                    low(x, 2.6, r),
                    low(x, 2.6, l),
                ];
                let (color, kind) = pane((z * 9.0 + side * 20.0) as i32);
                self.quad(q, color, kind);
            }
        }
    }
    fn tree(&mut self, at: Vec3, h: f32, pine: bool, shade: f32) {
        let bark = blend(NIGHT, SAND, 0.4);
        self.tube(at - Vec3::Y, h * 0.3 + 1.0, (h * 0.05, h * 0.04), 5, bark);
        if pine {
            let green = blend(blend(NIGHT, LIVE, 0.52), PALE, 0.06) * shade;
            for (k, r) in [(0.18, 0.27), (0.42, 0.21), (0.66, 0.14)] {
                self.tube(
                    at + Vec3::Y * h * k,
                    h * 0.38,
                    (h * r, 0.0),
                    7,
                    green * (1.0 + k * 0.5),
                );
            }
        } else {
            let green = blend(blend(NIGHT, LIVE, 0.68), SAND, 0.1) * shade;
            self.blob(
                at + Vec3::Y * h * 0.62,
                Vec3::new(0.33, 0.38, 0.33) * h,
                green,
                LIT,
                7,
            );
        }
    }
    /// A lumpy ball.
    fn blob(&mut self, at: Vec3, size: Vec3, color: Vec3, kind: f32, sides: i32) {
        let rows = sides / 2 + 1;
        let p = |i: i32, j: i32| {
            let i = i.rem_euclid(sides);
            let (a, b) = (i as f32 / sides as f32 * TAU, j as f32 / rows as f32 * PI);
            let lump = 0.86 + 0.28 * hash(i * 7 + at.x as i32, j * 13 + at.z as i32);
            let lump = if j == 0 || j == rows { 1.0 } else { lump };
            at + Vec3::new(b.sin() * a.sin(), -b.cos(), b.sin() * a.cos()) * size * lump
        };
        for j in 0..rows {
            for i in 0..sides {
                self.quad(
                    [p(i, j), p(i + 1, j), p(i + 1, j + 1), p(i, j + 1)],
                    color,
                    kind,
                );
            }
        }
    }
    fn torus(&mut self, r: f32, thick: f32, color: Vec3) {
        let p = |i: u32, j: u32| {
            let (a, b) = (i as f32 / 40.0 * TAU, j as f32 / 8.0 * TAU);
            let out = r + thick * b.cos();
            Vec3::new(a.cos() * out, a.sin() * out, thick * b.sin())
        };
        for i in 0..40 {
            for j in 0..8 {
                self.quad(
                    [p(i, j), p(i + 1, j), p(i + 1, j + 1), p(i, j + 1)],
                    color,
                    GLOW,
                );
            }
        }
    }
    fn hull(&mut self, len: f32, wide: f32, h: f32, color: Vec3, deck: Vec3) {
        let l = len / 2.0;
        let top = [
            Vec3::new(-wide, h, l),
            Vec3::new(wide, h, l),
            Vec3::new(wide, h, -l * 0.3),
            Vec3::new(0.0, h * 1.35, -l),
            Vec3::new(-wide, h, -l * 0.3),
        ];
        let low = top.map(|p| Vec3::new(p.x * 0.7, -0.6, p.z * 0.9));
        for i in 0..5 {
            let j = (i + 1) % 5;
            self.quad([low[i], low[j], top[j], top[i]], color, LIT);
        }
        for i in 1..4 {
            self.tri([top[0], top[i], top[i + 1]], deck, LIT);
        }
    }
}

// The colours of the landing page's scene (web/demo/src/places/kit.ts), as light:
// a dark green, the green of a live link, near-white and sand.
const NIGHT: Vec3 = Vec3::new(0.0033, 0.0110, 0.0080);
const LIVE: Vec3 = Vec3::new(0.050, 0.352, 0.235);
const PALE: Vec3 = Vec3::new(0.799, 0.855, 0.838);
const SAND: Vec3 = Vec3::new(0.597, 0.462, 0.254);

/// Mixed as the eye sees it, as the page does.
fn blend(a: Vec3, b: Vec3, k: f32) -> Vec3 {
    let eye = |c: Vec3| c.powf(1.0 / 2.2);
    eye(a).lerp(eye(b), k).powf(2.2)
}

impl World {
    pub fn new() -> Self {
        let mut ground = vec![0.0; N * N];
        for j in 0..N {
            for i in 0..N {
                let p = Vec2::new(i as f32, j as f32) * CELL - HALF;
                ground[j * N + i] = shape(p);
            }
        }
        let mut w = World {
            pad: Vec3::ZERO,
            pad_heading: 0.62,
            rings: Vec::new(),
            tops: vec![f32::MIN; N * N],
            ground,
            meshes: Vec::new(),
        };
        w.pad = Vec3::new(PAD.x, w.ground(PAD.x, PAD.y), PAD.y);
        let mut m = Mesh(Vec::new());
        w.terrain(&mut m);
        w.sea(&mut m);
        w.buildings(&mut m);
        w.trees(&mut m);
        w.meshes = vec![m.0, rotor(), sailboat(), trawler(), ring(), puff(), bird()];
        w.rings = [
            (72.0, 150.0, 23.0),
            (150.0, 118.0, 32.0),
            (268.0, 128.0, 20.0),
            (215.0, -20.0, 28.0),
            (75.0, -60.0, 30.0),
            (-15.0, -130.0, 26.0),
            (-190.0, -40.0, 26.0),
            (-150.0, 130.0, 24.0),
            (-36.0, 365.0, 38.0),
            (45.0, 262.0, 16.0),
        ]
        .map(|(x, z, up)| Ring {
            pos: Vec3::new(x, w.ground(x, z).max(0.0) + up, z),
            yaw: 0.0,
        })
        .to_vec();
        // Each ring faces halfway between where you come from and where you go.
        let n = w.rings.len();
        for i in 0..n {
            let from = if i == 0 { w.pad } else { w.rings[i - 1].pos };
            let d = (w.rings[i].pos - from).normalize()
                + (w.rings[(i + 1) % n].pos - w.rings[i].pos).normalize();
            w.rings[i].yaw = d.x.atan2(-d.z);
        }
        w
    }

    fn sample(&self, grid: &[f32], x: f32, z: f32) -> f32 {
        let lim = N as f32 - 1.001;
        let (x, z) = (
            ((x + HALF) / CELL).clamp(0.0, lim),
            ((z + HALF) / CELL).clamp(0.0, lim),
        );
        let (i, j, fx, fz) = (x as usize, z as usize, x.fract(), z.fract());
        let g = |i: usize, j: usize| grid[j * N + i];
        mix(
            mix(g(i, j), g(i + 1, j), fx),
            mix(g(i, j + 1), g(i + 1, j + 1), fx),
            fz,
        )
    }

    pub fn ground(&self, x: f32, z: f32) -> f32 {
        self.sample(&self.ground, x, z)
    }

    /// The highest solid thing here: the sea, the ground, or what stands on it.
    pub fn floor(&self, x: f32, z: f32) -> f32 {
        let i = ((x + HALF) / CELL).round().clamp(0.0, N as f32 - 1.0) as usize;
        let j = ((z + HALF) / CELL).round().clamp(0.0, N as f32 - 1.0) as usize;
        self.ground(x, z).max(0.0).max(self.tops[j * N + i])
    }

    /// Open ground, out of the water and not steep, where the drone can stand.
    pub fn level(&self, x: f32, z: f32) -> bool {
        let g = |dx: f32, dz: f32| self.ground(x + dx, z + dz);
        let here = g(0.0, 0.0);
        here > 1.0
            && self.floor(x, z) < here + 0.6
            && (g(2.0, 0.0) - g(-2.0, 0.0)).abs() < 2.4
            && (g(0.0, 2.0) - g(0.0, -2.0)).abs() < 2.4
    }

    fn stand(&mut self, at: Vec2, r: f32, top: f32) {
        for j in 0..N {
            for i in 0..N {
                let p = Vec2::new(i as f32, j as f32) * CELL - HALF;
                if p.distance(at) <= r + CELL * 0.5 {
                    self.tops[j * N + i] = self.tops[j * N + i].max(top);
                }
            }
        }
    }

    fn terrain(&self, m: &mut Mesh) {
        let at = |i: usize, j: usize| {
            let p = Vec2::new(i as f32, j as f32) * CELL - HALF;
            Vec3::new(p.x, self.ground[j * N + i], p.y)
        };
        for j in 0..N - 1 {
            for i in 0..N - 1 {
                let c = [at(i, j), at(i, j + 1), at(i + 1, j + 1), at(i + 1, j)];
                if c.iter().all(|p| p.y < -9.0) {
                    continue;
                }
                let tris = if (i + j) % 2 == 0 {
                    [[c[0], c[1], c[2]], [c[0], c[2], c[3]]]
                } else {
                    [[c[0], c[1], c[3]], [c[1], c[2], c[3]]]
                };
                for t in tris {
                    let mid = (t[0] + t[1] + t[2]) / 3.0;
                    let up = (t[1] - t[0]).cross(t[2] - t[0]).normalize().y;
                    m.tri(t, soil(mid, up), LIT);
                }
            }
        }
    }

    /// The sea carries its depth in `color.x`, for the shader.
    fn sea(&self, m: &mut Mesh) {
        let step = 2 * (CELL as i32);
        let half = HALF as i32;
        let v = |x: i32, z: i32| Vertex {
            pos: [x as f32, 0.0, z as f32],
            normal: [0.0, 1.0, 0.0],
            color: [-self.ground(x as f32, z as f32), 0.0, 0.0],
            kind: WATER,
        };
        let mut quad = |x0: i32, z0: i32, x1: i32, z1: i32| {
            let c = [v(x0, z0), v(x0, z1), v(x1, z1), v(x1, z0)];
            m.0.extend([c[0], c[1], c[2], c[0], c[2], c[3]]);
        };
        for z in (-half..half).step_by(step as usize) {
            for x in (-half..half).step_by(step as usize) {
                quad(x, z, x + step, z + step);
            }
        }
        let far = 4000;
        quad(-far, -far, far, -half);
        quad(-far, half, far, far);
        quad(-far, -half, -half, half);
        quad(half, -half, far, half);
    }

    fn buildings(&mut self, m: &mut Mesh) {
        // The pad: a dark disc with a white ring and an H.
        let pad = self.pad;
        m.tube(pad - Vec3::Y, 1.12, (6.4, 6.4), 28, LIVE);
        m.tube(pad - Vec3::Y, 1.16, (5.8, 5.8), 28, blend(NIGHT, PALE, 0.2));
        let turn = -self.pad_heading;
        let (s, c) = turn.sin_cos();
        for (x, z, w, d) in [
            (-1.5, 0.0, 0.7, 4.6),
            (1.5, 0.0, 0.7, 4.6),
            (0.0, 0.0, 2.6, 0.7),
        ] {
            let at = pad + Vec3::new(c * x + s * z, 0.1, c * z - s * x);
            m.cuboid(at, Vec3::new(w, 0.1, d), turn, PALE);
        }
        self.stand(PAD, 5.0, pad.y + 0.2);

        // The lighthouse and its keeper's house.
        let base = Vec3::new(
            LIGHTHOUSE.x,
            self.ground(LIGHTHOUSE.x, LIGHTHOUSE.y),
            LIGHTHOUSE.y,
        );
        m.tube(
            base - Vec3::Y * 2.0,
            3.0,
            (5.2, 4.8),
            14,
            blend(NIGHT, PALE, 0.5),
        );
        for k in 0..6 {
            let (y, r) = (1.0 + k as f32 * 4.0, 3.5 - k as f32 * 0.24);
            let color = if k % 2 == 0 { PALE } else { LIVE };
            m.tube(base + Vec3::Y * y, 4.0, (r, r - 0.24), 14, color);
        }
        let top = base + Vec3::Y * 25.0;
        m.tube(top, 0.6, (3.1, 3.1), 14, Vec3::splat(0.12));
        m.tube(
            top + Vec3::Y * 0.6,
            2.6,
            (1.5, 1.5),
            10,
            Vec3::new(1.0, 0.88, 0.5),
        );
        m.tube(top + Vec3::Y * 3.2, 1.9, (2.3, 0.0), 14, LIVE);
        self.stand(LIGHTHOUSE, 4.0, top.y + 5.5);
        let at = base + Vec3::new(-10.0, 0.0, 3.0);
        m.house(at, Vec3::new(5.5, 3.2, 8.0), 0.4, PALE, LIVE);
        self.stand(Vec2::new(at.x, at.z), 4.0, at.y + 6.0);

        // The village: rows that follow the shore, with a church.
        let walls = [
            PALE,
            blend(LIVE, PALE, 0.12),
            SAND,
            blend(NIGHT, LIVE, 0.75),
            PALE,
        ];
        let roofs = [blend(NIGHT, LIVE, 0.45), blend(NIGHT, PALE, 0.28)];
        for row in 0..4 {
            for k in 0..6 {
                let (a, b) = (hash(row * 31 + k, 5), hash(k, row * 17 + 3));
                let p = VILLAGE
                    + Vec2::new(
                        (k as f32 - 2.5) * 15.0 + a * 5.0,
                        (row as f32 - 1.5) * 19.0 + b * 5.0,
                    );
                if (row, k) == (1, 2) || (row, k) == (1, 3) || a > 0.93 {
                    continue;
                }
                let at = Vec3::new(p.x, self.ground(p.x, p.y), p.y);
                let size = Vec3::new(6.0 + a * 1.5, 3.4 + b * 2.2, 8.0 + b * 3.5);
                let turn = if a > 0.5 { 0.12 } else { PI / 2.0 + 0.1 };
                let wall = walls[(a * 97.0) as usize % walls.len()];
                m.house(at, size, turn, wall, roofs[(b * 89.0) as usize % 2]);
                self.stand(p, 4.5, at.y + size.y + 3.2);
            }
        }
        let at = Vec3::new(
            VILLAGE.x,
            self.ground(VILLAGE.x, VILLAGE.y),
            VILLAGE.y - 9.0,
        );
        m.house(at, Vec3::new(8.0, 6.5, 16.0), 0.0, PALE, roofs[1]);
        m.cuboid(at + Vec3::Z * 9.5, Vec3::new(4.4, 13.0, 4.4), 0.0, PALE);
        let spire = at + Vec3::new(0.0, 13.0, 9.5);
        m.tube(spire, 8.0, (3.2, 0.0), 4, roofs[1]);
        self.stand(Vec2::new(at.x, at.z), 8.0, at.y + 11.0);
        self.stand(Vec2::new(at.x, at.z + 9.5), 2.5, at.y + 21.0);

        // The pier, from the village out over the water.
        let wood = blend(NIGHT, SAND, 0.62);
        let mut z = VILLAGE.y + 40.0;
        while z < VILLAGE.y + 132.0 {
            if self.ground(VILLAGE.x, z) < 2.2 {
                let at = Vec3::new(VILLAGE.x, 1.9, z);
                m.cuboid(
                    at,
                    Vec3::new(4.0, 0.35, 3.8),
                    0.0,
                    wood * (0.9 + 0.2 * hash(z as i32, 1)),
                );
                for x in [-1.8, 1.8] {
                    m.tube(
                        at + Vec3::new(x, -7.0, 0.0),
                        8.4,
                        (0.25, 0.25),
                        6,
                        wood * 0.6,
                    );
                }
                self.stand(Vec2::new(at.x, z), 1.5, 2.4);
            }
            z += 4.0;
        }

        // Wind turbines in the sea.
        for t in TURBINES {
            let at = Vec3::new(t.x, 0.0, t.y);
            m.tube(at - Vec3::Y * 9.0, 12.0, (2.6, 2.6), 12, LIVE);
            m.tube(at + Vec3::Y * 3.0, HUB - 3.0, (1.7, 1.0), 14, PALE);
            m.cuboid(
                at + Vec3::new(0.0, HUB - 1.2, 0.8),
                Vec3::new(2.4, 2.6, 6.5),
                0.0,
                PALE,
            );
            self.stand(t, 2.5, HUB + 2.0);
        }
    }

    fn trees(&mut self, m: &mut Mesh) {
        let mut placed = 0;
        for k in 0..9000 {
            let p = (Vec2::new(hash(k, 101), hash(k, 202)) * 2.0 - 1.0) * 300.0;
            let h = self.ground(p.x, p.y);
            let slope =
                (self.ground(p.x + 3.0, p.y) - h).abs() + (self.ground(p.x, p.y + 3.0) - h).abs();
            let clear = p.distance(PAD) > 24.0
                && p.distance(VILLAGE) > 56.0
                && p.distance(LIGHTHOUSE) > 24.0;
            let forest = fractal(p / 45.0 + Vec2::splat(9.0));
            if !(4.0..58.0).contains(&h) || slope > 4.2 || !clear || forest < 0.47 {
                continue;
            }
            let tall = 5.5 + 5.0 * hash(k, 303);
            let pine = h > 20.0 || hash(k, 404) > 0.55;
            m.tree(
                Vec3::new(p.x, h, p.y),
                tall,
                pine,
                0.8 + 0.45 * hash(k, 505),
            );
            let (i, j) = (
                ((p.x + HALF) / CELL).round() as usize,
                ((p.y + HALF) / CELL).round() as usize,
            );
            self.tops[j * N + i] = self.tops[j * N + i].max(h + tall * 0.85);
            placed += 1;
            if placed == 2200 {
                break;
            }
        }
    }

    /// Everything that moves, `t` seconds after the start. `next` is the ring to
    /// fly through.
    pub fn moving(&self, t: f32, next: usize) -> Vec<Moving> {
        let mut out = Vec::new();
        let mut put = |mesh, at, tint| out.push(Moving { mesh, at, tint });
        for (k, p) in TURBINES.iter().enumerate() {
            let hub = Mat4::from_translation(Vec3::new(p.x, HUB, p.y - 3.2));
            let spin = Mat4::from_rotation_z(t * 1.25 + k as f32 * 1.7);
            put(ROTOR, hub * spin, Vec3::ONE);
        }
        // Boats go round in slow circles, bow first.
        for (k, (x, z, r, speed, mesh)) in [
            (330.0, 250.0, 60.0, 3.2, SAILBOAT),
            (60.0, 318.0, 26.0, 2.2, SAILBOAT),
            (228.0, 268.0, 24.0, 3.0, TRAWLER),
            (-330.0, 120.0, 55.0, 3.6, SAILBOAT),
            (360.0, -90.0, 40.0, 4.0, TRAWLER),
            (-60.0, -350.0, 60.0, 3.5, SAILBOAT),
        ]
        .into_iter()
        .enumerate()
        {
            let a = t * speed / r + k as f32;
            let at = Vec3::new(
                x + a.sin() * r,
                (t * 1.1 + k as f32).sin() * 0.15,
                z + a.cos() * r,
            );
            let rock = Mat4::from_rotation_z((t * 0.9 + k as f32 * 2.0).sin() * 0.05);
            let m = Mat4::from_translation(at) * Mat4::from_rotation_y(a - PI / 2.0) * rock;
            put(mesh, m, Vec3::ONE);
        }
        for (i, r) in self.rings.iter().enumerate() {
            let pulse = 1.0 + 0.05 * (t * 3.0).sin();
            let (tint, size) = if i == next {
                (Vec3::new(1.5, 1.02, 0.42), pulse)
            } else {
                (LIVE * 1.5, 0.8)
            };
            let m = Mat4::from_translation(r.pos) * Mat4::from_rotation_y(-r.yaw);
            put(RING, m * Mat4::from_scale(Vec3::splat(size)), tint);
        }
        for k in 0..26 {
            let (a, b, c) = (hash(k, 7), hash(k, 8), hash(k, 9));
            let x = (a * 3000.0 + t * 3.0).rem_euclid(3000.0) - 1500.0;
            let at = Vec3::new(x, 230.0 + 90.0 * c, b * 3000.0 - 1500.0);
            let size = Vec3::new(1.2 + a, 0.6 + 0.4 * b, 1.0 + c) * (0.8 + b);
            let m = Mat4::from_translation(at) * Mat4::from_scale(size);
            put(PUFF, m * Mat4::from_rotation_y(a * TAU), Vec3::ONE);
        }
        // Gulls: a wing each, mirrored.
        for k in 0..9 {
            let f = k as f32;
            let (r, a) = (26.0 + 5.0 * f, t * 0.32 + f * 0.85);
            let at = LIGHTHOUSE - Vec2::new(34.0, 0.0) + Vec2::new(a.sin(), a.cos()) * r;
            let at = Vec3::new(at.x, 30.0 + 7.0 * (t * 0.3 + f).sin(), at.y);
            let m = Mat4::from_translation(at) * Mat4::from_rotation_y(a - PI / 2.0);
            let flap = (t * 7.0 + f * 2.0).sin() * 0.55 + 0.15;
            put(BIRD, m * Mat4::from_rotation_z(flap), Vec3::ONE);
            put(
                BIRD,
                m * Mat4::from_rotation_y(PI) * Mat4::from_rotation_z(flap),
                Vec3::ONE,
            );
        }
        out
    }
}

fn soil(p: Vec3, up: f32) -> Vec3 {
    let n = fractal(Vec2::new(p.x, p.z) / 24.0);
    let grain = 0.9 + 0.2 * hash(p.x as i32 * 3, p.z as i32 * 5);
    let sand = SAND * 0.8;
    let grass = blend(blend(NIGHT, LIVE, 0.46), SAND, 0.1);
    let grass = grass.lerp(blend(blend(NIGHT, LIVE, 0.6), SAND, 0.17), n);
    let heath = blend(blend(NIGHT, LIVE, 0.5), SAND, 0.35);
    let rock = blend(blend(NIGHT, PALE, 0.42), SAND, 0.2);
    let snow = PALE * 0.9;
    let mut c = sand.lerp(grass, smooth(2.2, 4.0, p.y + n * 1.5));
    c = c.lerp(heath, smooth(38.0, 62.0, p.y + n * 14.0));
    c = c.lerp(rock, smooth(0.84, 0.68, up) * smooth(3.0, 9.0, p.y));
    c = c.lerp(rock, smooth(62.0, 80.0, p.y + n * 12.0));
    c = c.lerp(
        snow,
        smooth(86.0, 96.0, p.y + n * 14.0) * smooth(0.45, 0.7, up),
    );
    c * grain
}

fn rotor() -> Vec<Vertex> {
    let mut m = Mesh(Vec::new());
    m.blob(Vec3::ZERO, Vec3::splat(1.5), PALE, LIT, 8);
    for k in 0..3 {
        let turn = Mat4::from_rotation_z(k as f32 * TAU / 3.0);
        let p = |x: f32, y: f32, z: f32| turn.transform_point3(Vec3::new(x, y, z));
        // Seen from both sides, thin and tapered.
        for (z, s) in [(-0.25, -1.0), (0.05, 1.0)] {
            let a = [
                p(-0.9 * s, 1.0, z),
                p(1.1 * s, 1.0, z),
                p(0.25 * s, 23.0, z),
                p(-0.2 * s, 23.0, z),
            ];
            m.quad(a, PALE, LIT);
        }
    }
    m.0
}

fn sailboat() -> Vec<Vertex> {
    let mut m = Mesh(Vec::new());
    m.hull(9.0, 1.5, 1.1, PALE, SAND);
    m.tube(
        Vec3::new(0.0, 1.0, -0.6),
        11.0,
        (0.12, 0.08),
        6,
        Vec3::splat(0.3),
    );
    let sails = [
        [
            Vec3::new(0.0, 2.2, -0.4),
            Vec3::new(0.9, 2.2, 4.0),
            Vec3::new(0.0, 11.6, -0.5),
        ],
        [
            Vec3::new(0.0, 1.9, -4.3),
            Vec3::new(0.7, 2.0, -0.9),
            Vec3::new(0.0, 10.4, -0.8),
        ],
    ];
    for [a, b, c] in sails {
        m.tri([a, b, c], Vec3::splat(0.92), LIT);
        m.tri([a, c, b], Vec3::splat(0.92), LIT);
    }
    m.0
}

fn trawler() -> Vec<Vertex> {
    let mut m = Mesh(Vec::new());
    m.hull(
        15.0,
        2.6,
        2.0,
        blend(LIVE, PALE, 0.12),
        blend(NIGHT, SAND, 0.7),
    );
    m.cuboid(
        Vec3::new(0.0, 2.0, -1.0),
        Vec3::new(3.4, 3.0, 4.0),
        0.0,
        PALE,
    );
    m.cuboid(
        Vec3::new(0.0, 3.6, -1.0),
        Vec3::new(3.6, 0.8, 4.1),
        0.0,
        blend(NIGHT, LIVE, 0.2),
    );
    m.cuboid(
        Vec3::new(0.0, 5.0, -1.0),
        Vec3::new(3.9, 0.3, 4.5),
        0.0,
        LIVE,
    );
    m.tube(Vec3::new(0.0, 2.0, 4.0), 7.0, (0.18, 0.12), 6, SAND);
    m.0
}

fn ring() -> Vec<Vertex> {
    let mut m = Mesh(Vec::new());
    m.torus(RING_RADIUS, 0.55, Vec3::ONE);
    m.0
}

fn puff() -> Vec<Vertex> {
    let mut m = Mesh(Vec::new());
    for (x, y, z, r) in [
        (0.0, 0.0, 0.0, 34.0),
        (34.0, -4.0, 6.0, 25.0),
        (-32.0, -5.0, -4.0, 27.0),
        (12.0, 10.0, -14.0, 24.0),
        (-60.0, -10.0, 4.0, 16.0),
        (60.0, -10.0, 0.0, 15.0),
    ] {
        m.blob(
            Vec3::new(x, y, z),
            Vec3::new(r, r * 0.55, r),
            Vec3::ONE,
            CLOUD,
            12,
        );
    }
    m.0
}

fn bird() -> Vec<Vertex> {
    let mut m = Mesh(Vec::new());
    let (a, b, c) = (
        Vec3::new(0.0, 0.0, -0.5),
        Vec3::new(1.9, 0.25, 0.25),
        Vec3::new(0.0, 0.0, 0.5),
    );
    m.tri([a, b, c], PALE, LIT);
    m.tri([a, c, b], PALE, LIT);
    m.0
}
