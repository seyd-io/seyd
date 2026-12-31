// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// Delivery robots on the pavement of a city. 5G, from a mast on a roof.
import * as THREE from 'three';
import { RoundedBoxGeometry } from 'three/addons/geometries/RoundedBoxGeometry.js';
import { add, drawn, dusk, flat, LAND, mark, mix, paint, randomiser, spot, type Feed, type Palette, type Place } from './kit';

/** A house front with some of its windows lit. */
function front({ night, live, lit, sand }: Palette, wall: number, cols: number, rows: number, seed: number): THREE.MeshStandardMaterial {
  const rnd = randomiser(seed), hex = (c: THREE.Color): string => `#${c.getHexString()}`;
  const base = mix(night, mix(live, lit, 0.35), wall), on: [number, number, number][] = [];
  const paintOn = (glow: boolean) => (c: CanvasRenderingContext2D): void => {
    c.fillStyle = glow ? '#000' : hex(base);
    c.fillRect(0, 0, cols * 32, rows * 40);
    if (glow) { for (const [x, y, k] of on) { c.fillStyle = hex(mix(night, sand, k)); c.fillRect(x, y, 14, 20); } return; }
    for (let i = 0; i < cols; i++) for (let j = 0; j < rows; j++) {
      const x = i * 32 + 9, y = j * 40 + 9;
      c.fillStyle = hex(mix(night, live, 0.16));
      c.fillRect(x, y, 14, 20);
      if (rnd() < 0.36) on.push([x, y, 0.55 + rnd() * 0.45]);
    }
  };
  const map = drawn(cols * 32, rows * 40, paintOn(false)), emissiveMap = drawn(cols * 32, rows * 40, paintOn(true));
  return new THREE.MeshStandardMaterial({ map, emissiveMap, emissive: 0xffffff, emissiveIntensity: 0.9, roughness: 0.85 });
}

function house(colours: Palette, w: number, h: number, d: number, wall: number, seed: number, cell = 0.42): THREE.Mesh {
  const n = (x: number): number => Math.max(1, Math.round(x / cell));
  const roof = paint(mix(colours.night, colours.live, wall * 0.7), 0.9);
  const a = front(colours, wall, n(w), n(h * 0.8), seed), b = front(colours, wall * 0.8, n(d), n(h * 0.8), seed + 5);
  return new THREE.Mesh(new THREE.BoxGeometry(w, h, d).translate(0, h / 2, 0), [b, b, roof, roof, a, a]);
}

function courier({ night, live, lit }: Palette): THREE.Group {
  const r = new THREE.Group();
  const shell = paint(mix(night, lit, 0.95), 0.4), dark = paint(mix(night, lit, 0.2), 0.6), green = paint(live, 0.5);
  add(r, new RoundedBoxGeometry(1.05, 0.42, 0.68, 4, 0.12), shell, 0, 0.5, 0);
  add(r, new RoundedBoxGeometry(0.98, 0.1, 0.62, 3, 0.05), green, -0.02, 0.73, 0);
  add(r, new RoundedBoxGeometry(0.06, 0.2, 0.5, 2, 0.03), dark, 0.51, 0.52, 0);
  for (const z of [-0.17, 0.17]) add(r, new THREE.SphereGeometry(0.045, 10, 8), flat(lit), 0.54, 0.52, z);
  for (const x of [-0.36, 0, 0.36]) add(r, new THREE.CylinderGeometry(0.17, 0.17, 0.78, 18).rotateX(Math.PI / 2), dark, x, 0.17, 0);
  add(r, new THREE.CylinderGeometry(0.012, 0.012, 0.95, 6), dark, -0.46, 1.15, -0.2);
  add(r, new THREE.BoxGeometry(0.24, 0.15, 0.01), green, -0.34, 1.54, -0.2);
  return r;
}

function walker(colours: Palette, k: number): THREE.Group {
  const { night, live, lit, sand } = colours, p = new THREE.Group();
  const coat = paint(mix(night, [mix(live, lit, 0.2), lit, sand][k % 3], 0.35 + 0.12 * (k % 4)), 0.8), skin = paint(mix(night, sand, 0.75), 0.8);
  add(p, new THREE.CapsuleGeometry(0.2, 0.55, 6, 14), coat, 0, 1.12, 0).scale.z = 0.75;
  add(p, new THREE.SphereGeometry(0.125, 16, 12), skin, 0, 1.68, 0);
  for (const s of [-1, 1]) {
    const leg = new THREE.Group();
    leg.position.set(s * 0.09, 0.82, 0);
    add(leg, new THREE.CylinderGeometry(0.075, 0.055, 0.82, 10), paint(mix(night, lit, 0.16), 0.8), 0, -0.41, 0);
    p.add(leg);
  }
  return p;
}
function stride(p: THREE.Object3D, t: number): void {
  p.children[2].rotation.x = Math.sin(t) * 0.45;
  p.children[3].rotation.x = -Math.sin(t) * 0.45;
}

function lamp({ night, lit, sand }: Palette, tall: number): THREE.Group {
  const l = new THREE.Group(), dark = paint(mix(night, lit, 0.3), 0.7);
  add(l, new THREE.CylinderGeometry(tall * 0.011, tall * 0.017, tall, 8), dark, 0, tall / 2, 0);
  add(l, new THREE.BoxGeometry(tall * 0.17, tall * 0.016, tall * 0.03), dark, tall * 0.07, tall, 0);
  add(l, new THREE.SphereGeometry(tall * 0.026, 12, 8), flat(mix(sand, lit, 0.3)), tall * 0.14, tall * 0.985, 0);
  return l;
}

function tree({ night, live, lit }: Palette, tall: number, k: number): THREE.Group {
  const t = new THREE.Group();
  add(t, new THREE.CylinderGeometry(tall * 0.025, tall * 0.035, tall * 0.5, 8), paint(mix(night, lit, 0.22), 0.9), 0, tall * 0.25, 0);
  const leaf = paint(mix(night, live, k), 0.95);
  add(t, new THREE.SphereGeometry(tall * 0.27, 18, 14), leaf, 0, tall * 0.68, 0).scale.y = 1.2;
  add(t, new THREE.SphereGeometry(tall * 0.19, 16, 12), leaf, tall * 0.13, tall * 0.56, tall * 0.06);
  return t;
}

/** The robot's picture: along the pavement, at the height of a child. */
function pavement(colours: Palette): Feed {
  const { night, live, lit, sand } = colours;
  const scene = new THREE.Scene(), camera = new THREE.PerspectiveCamera(62, 16 / 9, 0.05, 160);
  scene.background = dusk(colours);
  scene.fog = new THREE.Fog(mix(mix(night, live, 0.55), lit, 0.08), 12, 74);
  scene.add(new THREE.HemisphereLight(mix(live, lit, 0.75), mix(night, live, 0.3), 1.5));
  const sun = new THREE.DirectionalLight(mix(sand, lit, 0.35), 1.9);
  sun.position.set(6, 9, 6);
  scene.add(sun);
  const slabs = drawn(256, 256, (c) => {
    c.fillStyle = `#${mix(night, lit, 0.5).getHexString()}`;
    c.fillRect(0, 0, 256, 256);
    c.strokeStyle = `#${mix(night, lit, 0.36).getHexString()}`;
    c.lineWidth = 5;
    c.strokeRect(0, 0, 128, 256); c.strokeRect(128, -128, 128, 256);
  });
  slabs.wrapS = slabs.wrapT = THREE.RepeatWrapping;
  slabs.repeat.set(2, 60);
  slabs.anisotropy = 8;
  add(scene, new THREE.PlaneGeometry(4.4, 120).rotateX(-Math.PI / 2), new THREE.MeshStandardMaterial({ map: slabs, roughness: 0.9 }), 0, 0, -50);
  add(scene, new THREE.BoxGeometry(0.22, 0.16, 120), paint(mix(night, lit, 0.66), 0.8), 2.3, -0.05, -50);
  add(scene, new THREE.PlaneGeometry(7, 120).rotateX(-Math.PI / 2), paint(mix(night, lit, 0.22), 0.95), 5.9, -0.13, -50);
  add(scene, new THREE.PlaneGeometry(4, 120).rotateX(-Math.PI / 2), paint(mix(night, lit, 0.42), 0.95), 11.4, 0, -50);

  // Everything along the street comes back at the far end once it is passed.
  const ROUND = 72, passing: { o: THREE.Object3D; x: number; z: number; own: number; gait: number }[] = [];
  const along = (o: THREE.Object3D, x: number, z: number, own = 0, gait = 0): void => {
    o.position.x = x;
    scene.add(o);
    passing.push({ o, x, z, own, gait });
  };
  const rnd = randomiser(5);
  for (let i = 0; i < 9; i++) {
    along(house(colours, 7.8, 7 + rnd() * 8, 6, 0.36 + rnd() * 0.2, 11 + i, 1.35), -6.3, i * 8);
    along(house(colours, 7.8, 8 + rnd() * 12, 6, 0.34 + rnd() * 0.2, 41 + i, 1.35), 16.4, i * 8 + 3);
    if (i % 2) along(lamp(colours, 4.2), 1.95, i * 8); else along(tree(colours, 4.4 + rnd(), 0.5 + rnd() * 0.15), 1.8, i * 8 + 2);
  }
  for (const [o] of passing.map((p) => [p.o])) if (o instanceof THREE.Mesh) o.rotation.y = o.position.x < 0 ? Math.PI / 2 : -Math.PI / 2;
  [[-1.2, 6, 0.7], [0.95, 13, -1.3], [-0.5, 27, -1.1], [1.1, 38, 0.8], [-1.3, 47, -1.2], [0.2, 60, 0.9]].forEach(([x, z, own], i) => {
    const w = walker(colours, i);
    w.rotation.y = own > 0 ? Math.PI : 0;
    along(w, x, z, own, 6);
  });
  const mate = courier(colours);
  mate.rotation.y = -Math.PI / 2;
  along(mate, -1.1, 20, -0.9);
  for (let i = 0; i < 6; i++) along(add(scene, new THREE.BoxGeometry(6.2, 0.01, 0.55), paint(mix(night, lit, 0.85), 0.9), 0, -0.12, 0), 5.9, 30 + i * 1.1);

  // Its own lid and lamp, at the lower edge of its picture.
  const lid = add(camera, new RoundedBoxGeometry(1.1, 0.12, 0.8, 4, 0.05), paint(mix(live, lit, 0.1), 0.45), 0, -0.6, -0.62);
  lid.rotation.x = 0.06;
  scene.add(camera);
  return {
    scene, camera,
    step(t, x, y) {
      const gone = t * 1.5;
      camera.position.set(x * 0.95, 0.78 + Math.sin(t * 9) * 0.003, 0);
      camera.rotation.set(-0.02 + y * 0.05, -x * 0.16 + Math.sin(t * 0.4) * 0.02, 0, 'YXZ');
      for (const p of passing) {
        p.o.position.z = 7 - (((p.z + 7 - gone + p.own * t) % ROUND) + ROUND) % ROUND;
        if (p.own) { // whoever comes towards it steps aside
          const from = p.x - camera.position.x, near = THREE.MathUtils.smoothstep(p.o.position.z, -7, -1.5);
          p.o.position.x = p.x + (from < 0 ? -1 : 1) * Math.max(0, 1.5 - Math.abs(from)) * near;
        }
        if (p.gait) stride(p.o, t * p.gait + p.z);
      }
    },
  };
}

export function city(colours: Palette): Place {
  const { night, live, lit } = colours;
  const group = new THREE.Group();
  const y = LAND;
  add(group, new THREE.BoxGeometry(44, 0.1, 5.2), paint(mix(night, lit, 0.24), 0.95), 0, y + 0.02, -2.45);
  add(group, new THREE.BoxGeometry(44, 0.1, 2.4), paint(mix(night, lit, 0.12), 0.95), 0, y + 0.03, -4.4);
  for (let x = -21; x < 22; x += 1.5) add(group, new THREE.BoxGeometry(0.7, 0.02, 0.07), paint(mix(night, lit, 0.55), 0.9), x, y + 0.09, -4.4);
  const rnd = randomiser(3);
  // Low on the side where the page's text is, tall between it and the screen.
  for (let x = -19, i = 0; x < 22; i++) {
    const w = 1.7 + rnd() * 1.3, middle = x + w / 2;
    const h = middle < -0.6 || middle > 8 ? 1.2 + rnd() * 0.9 : 3 + rnd() * 2.6;
    const b = house(colours, w - 0.12, h, 2.4, 0.2 + rnd() * 0.12, 70 + i);
    b.position.set(middle, y, -7.6);
    group.add(b);
    x += w;
  }
  for (let i = 0; i < 24; i++) {
    const x = -20 + i * 1.9 + rnd(), tall = x < 0 || x > 9 ? 1.6 + rnd() * 1.4 : 5 + rnd() * 5;
    const b = house(colours, 1.5 + rnd(), tall, 2, 0.13 + rnd() * 0.05, 120 + i, 0.55);
    b.position.set(x, y, -15 - rnd() * 6);
    group.add(b);
  }
  // The one the mast stands on.
  const under = house(colours, 2.3, 5.1, 2.4, 0.34, 9);
  under.position.set(2.1, y, -6.9);
  group.add(under);
  const mast = new THREE.Group(), steel = paint(mix(night, lit, 0.7), 0.5), panel = paint(mix(night, lit, 0.95), 0.5);
  mast.position.set(2.1, y + 5.1, -6.9);
  add(mast, new THREE.CylinderGeometry(0.05, 0.08, 1.7, 10), steel, 0, 0.85, 0);
  for (const a of [0.5, 2.6, 4.7]) add(mast, new RoundedBoxGeometry(0.17, 0.72, 0.09, 2, 0.03), panel, Math.sin(a) * 0.24, 1.32, Math.cos(a) * 0.24).rotation.y = a;
  add(mast, new THREE.SphereGeometry(0.05, 10, 8), flat(live), 0, 1.75, 0);
  group.add(mast);
  for (const x of [-9.4, -4.9, -0.7, 3.2, 8]) { const l = lamp(colours, 1.75); l.position.set(x, y, -3); group.add(l); }
  for (const [x, k] of [[-7.6, 0.4], [-2.9, 0.46], [1.1, 0.42], [5.2, 0.4], [-12, 0.42]]) { const t = tree(colours, 1.7, k); t.position.set(x, y, -5.9); group.add(t); }
  const people = [[-5.8, 0.33], [0.9, -0.28], [-10.5, 0.3]].map(([x, v], i) => {
    const p = walker(colours, i);
    p.scale.setScalar(0.52);
    p.rotation.y = v > 0 ? Math.PI / 2 : -Math.PI / 2;
    group.add(p);
    return { p, x, v };
  });
  let side: 1 | -1 = 1;
  const lead = courier(colours), second = courier(colours), third = courier(colours);
  second.scale.setScalar(0.72);
  third.scale.setScalar(0.62);
  group.add(lead, second, third);
  return {
    group, feed: pavement(colours), station: '', machine: 'Delivery robots', uplink: '5G',
    views: [[-0.7, 0], [0.5, 0.1], [0.75, -0.1], [-0.2, 0.1], [0.15, 0]],
    read: (x, _y, t) => [`Speed ${(5.4 - Math.abs(x) * 0.5 + Math.sin(t) * 0.1).toFixed(1)} km/h`, `Heading ${String(Math.round(21 + x * 9)).padStart(3, '0')}°`],
    arrange(v) { group.scale.setScalar(v.beside ? 1 : 0.82); side = v.beside ? 1 : -1; },
    step(t, x) {
      // They go back and forth, slowly, so that the links stay short.
      lead.position.set(-1.7 + Math.sin(t * 0.16) * 0.9, y + 0.06, -0.62 + x * 0.12);
      lead.rotation.y = -x * 0.12;
      second.position.set(-5.6 + Math.sin(t * 0.13 + 2) * 1.1, y + 0.06, -1.7);
      third.position.set(1.3 - Math.sin(t * 0.14) * 0.8, y + 0.06, -2.3);
      third.rotation.y = Math.PI;
      for (const w of people) {
        w.p.position.set((((w.x + w.v * t + 14) % 24) + 24) % 24 - 14, y + 0.06, -1.3 - (w.x % 1) * 0.6);
        stride(w.p, t * 5 + w.x);
      }
    },
    hops: () => {
      const top = (): THREE.Vector3 => spot(mast, 0, 1.4, 0.2);
      return [
        { from: spot(lead, -0.46, 1.65, -0.2), to: top(), bend: [-0.6, 0.6], radio: true },
        { from: spot(second, -0.46, 1.65, -0.2), to: top(), bend: [-0.8, 0.7], radio: true },
        { from: spot(third, -0.46, 1.65, -0.2), to: top(), bend: [0.4, 0.2], radio: true },
        { from: spot(mast, 0, 1.75, 0), to: spot(mast, 0, 1.76, 0), radio: false },
      ];
    },
    marks: () => ({
      station: mark(spot(mast), 0, 0),
      machine: mark(spot(lead), 0, 0, 20),
      uplink: mark(spot(mast, 0, 1.3, 0), side, 14),
    }),
  };
}
