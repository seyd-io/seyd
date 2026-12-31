// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// A research ship on the ocean and the ROV it has lowered to a vent on the
// seabed. A tether to the ship, and a satellite from there.
import * as THREE from 'three';
import { RoundedBoxGeometry } from 'three/addons/geometries/RoundedBoxGeometry.js';
import { add, mark, mix, randomiser, type Feed, type Palette, type Place } from './kit';

// ── what the ROV sees: a vent on the seabed, in its own lights ──
function seabed({ night, live, lit, sand }: Palette): Feed {
  const scene = new THREE.Scene();
  const water = mix(night, live, 0.34);
  scene.background = water;
  scene.fog = new THREE.FogExp2(water, 0.115);
  const camera = new THREE.PerspectiveCamera(58, 16 / 9, 0.05, 60);
  scene.add(camera);
  scene.add(new THREE.HemisphereLight(mix(live, lit, 0.4), night, 0.9));
  for (const x of [-1.1, 1.1]) {
    const lamp = new THREE.SpotLight(lit, 50, 22, 0.62, 0.8, 1.7);
    lamp.position.set(x, 0.5, 0);
    lamp.target.position.set(x * 0.2, -0.5, -7);
    camera.add(lamp, lamp.target);
  }

  const height = (x: number, z: number): number =>
    0.34 * Math.sin(x * 0.7 + 1.3) * Math.cos(z * 0.55) + 0.16 * Math.sin(x * 1.9 + z * 1.3) +
    0.06 * Math.sin(x * 5.1 - z * 3.7) + 0.035 * Math.sin(x * 11 + z * 9) + 0.02 * (x * x + z * z) ** 0.5;
  const floor = new THREE.PlaneGeometry(44, 44, 200, 200).rotateX(-Math.PI / 2);
  const p = floor.attributes.position;
  for (let i = 0; i < p.count; i++) p.setY(i, height(p.getX(i), p.getZ(i)));
  floor.computeVertexNormals();
  add(scene, floor, new THREE.MeshStandardMaterial({ color: mix(night, sand, 0.62), roughness: 1 }));

  const rnd = randomiser(11);
  const rock = new THREE.MeshStandardMaterial({ color: mix(night, sand, 0.7), roughness: 0.95 });
  const rough = (g: THREE.BufferGeometry, by: number): THREE.BufferGeometry => {
    const a = g.attributes.position;
    for (let i = 0; i < a.count; i++) {
      const x = a.getX(i), y = a.getY(i), z = a.getZ(i);
      const k = 1 + by * (Math.sin(x * 9 + y * 7) * 0.5 + Math.sin(z * 11 - y * 5) * 0.5);
      a.setXYZ(i, x * k, y, z * k);
    }
    g.computeVertexNormals();
    return g;
  };
  // Chimneys, with the smoke that makes them worth the dive.
  const vents: THREE.Vector3[] = [];
  for (const [x, z, h, r] of [[0, 0, 2.5, 0.42], [-0.8, 0.35, 1.5, 0.32], [0.78, -0.3, 1.8, 0.34], [0.35, 0.65, 0.8, 0.27]]) {
    const y = height(x, z);
    add(scene, rough(new THREE.CylinderGeometry(r * 0.42, r * 1.5, h, 48, 40), 0.24), rock, x, y + h / 2 - 0.1, z);
    if (h > 1) vents.push(new THREE.Vector3(x, y + h - 0.12, z));
  }
  for (let i = 0; i < 46; i++) {
    const a = rnd() * 6.28, d = 1 + rnd() * 8, s = 0.08 + rnd() * 0.34;
    const x = Math.cos(a) * d, z = Math.sin(a) * d;
    const m = add(scene, rough(new THREE.SphereGeometry(s, 20, 14), 0.3), rock, x, height(x, z) + s * 0.2, z);
    m.rotation.set(rnd() * 3, rnd() * 3, 0);
  }
  const stalk = new THREE.MeshStandardMaterial({ color: mix(sand, lit, 0.7), roughness: 0.7 });
  const plumeTip = new THREE.MeshStandardMaterial({ color: mix(live, lit, 0.25), roughness: 0.6 });
  for (let i = 0; i < 44; i++) { // tube worms round the foot
    const a = rnd() * 6.28, d = 0.62 + rnd() * 0.75, h = 0.18 + rnd() * 0.36;
    const x = Math.cos(a) * d, z = Math.sin(a) * d;
    const w = add(scene, new THREE.CylinderGeometry(0.018, 0.024, h, 7), stalk, x, height(x, z) + h / 2, z);
    w.rotation.set((rnd() - 0.5) * 0.7, 0, (rnd() - 0.5) * 0.7);
    add(w, new THREE.SphereGeometry(0.036, 8, 6), plumeTip, 0, h / 2, 0);
  }

  // A soft round sprite, for smoke and for particles in the water.
  const dab = document.createElement('canvas');
  dab.width = dab.height = 64;
  const b = dab.getContext('2d')!;
  const soft = b.createRadialGradient(32, 32, 0, 32, 32, 32);
  soft.addColorStop(0, 'rgb(255 255 255 / 1)');
  soft.addColorStop(1, 'rgb(255 255 255 / 0)');
  b.fillStyle = soft;
  b.fillRect(0, 0, 64, 64);
  const dot = new THREE.CanvasTexture(dab);
  const smoke = vents.flatMap((v) => Array.from({ length: 16 }, (_, i) => {
    const s = new THREE.Sprite(new THREE.SpriteMaterial({ map: dot, color: mix(night, lit, 0.3), transparent: true, depthWrite: false }));
    scene.add(s);
    return { s, v, at: i / 16, turn: rnd() * 6.28 };
  }));
  const specks: number[] = [];
  for (let i = 0; i < 420; i++) specks.push((rnd() - 0.5) * 14, rnd() * 5, (rnd() - 0.5) * 14);
  const snow = new THREE.Points(
    new THREE.BufferGeometry().setAttribute('position', new THREE.Float32BufferAttribute(specks, 3)),
    new THREE.PointsMaterial({ map: dot, color: lit, size: 0.035, transparent: true, opacity: 0.55, depthWrite: false }));
  scene.add(snow);

  // The ROV's own arm, reaching into its picture.
  const arm = new THREE.Group();
  const steel = new THREE.MeshStandardMaterial({ color: mix(night, lit, 0.5), roughness: 0.4, metalness: 0.4 });
  const joint = new THREE.MeshStandardMaterial({ color: live, roughness: 0.5 });
  const rod = new THREE.CylinderGeometry(0.035, 0.045, 0.8, 14).rotateX(Math.PI / 2);
  add(arm, rod, steel, 0, 0, -0.4);
  add(arm, new THREE.SphereGeometry(0.066, 18, 12), joint, 0, 0, -0.8);
  const wrist = new THREE.Group();
  wrist.position.z = -0.8;
  wrist.rotation.set(0.12, 0.5, 0);
  arm.add(wrist);
  add(wrist, new THREE.CylinderGeometry(0.026, 0.03, 0.42, 12).rotateX(Math.PI / 2), steel, 0, 0, -0.22);
  for (const side of [-1, 1]) {
    const f = add(wrist, new RoundedBoxGeometry(0.022, 0.05, 0.2, 2, 0.01), steel, side * 0.045, 0, -0.52);
    f.rotation.y = side * -0.28;
  }
  arm.position.set(0.72, -0.5, -0.5);
  arm.rotation.set(0.2, 0.22, 0);
  camera.add(arm);

  return {
    scene, camera,
    step(t: number, x: number, y: number): void {
      const a = x * 0.62 + Math.sin(t * 0.21) * 0.06;
      const d = 4.5 + Math.sin(t * 0.17) * 0.12;
      camera.position.set(Math.sin(a) * d, 1.62 + y * 0.6 + Math.sin(t * 0.5) * 0.035, Math.cos(a) * d);
      camera.lookAt(x * 0.35, 1.25 + y * 0.15, 0);
      camera.rotateZ(Math.sin(t * 0.37) * 0.012);
      wrist.rotation.y = 0.5 + Math.sin(t * 0.4) * 0.05;
      for (const k of smoke) {
        const u = (k.at + t * 0.075) % 1;
        k.s.position.set(k.v.x + Math.sin(k.turn + u * 5) * 0.16 * u + u * u * 0.5, k.v.y + u * 2.3, k.v.z + Math.cos(k.turn) * 0.12 * u);
        k.s.scale.setScalar(0.2 + u * 0.95);
        k.s.material.opacity = 0.42 * Math.min(1, u * 8) * (1 - u);
      }
      snow.position.set(Math.sin(t * 0.1) * 0.3, -((t * 0.05) % 0.6), 0);
    },
  };
}

// ── the ship, side on, its stern towards the ROV ──
function buildShip({ night, live, lit }: Palette) {
  const ship = new THREE.Group();
  const hullPaint = new THREE.MeshStandardMaterial({ color: mix(live, lit, 0.12), roughness: 0.6 });
  const white = new THREE.MeshStandardMaterial({ color: mix(night, lit, 0.92), roughness: 0.55 });
  const grey = new THREE.MeshStandardMaterial({ color: mix(night, lit, 0.45), roughness: 0.6 });
  const lamp = new THREE.MeshBasicMaterial({ color: lit });
  const glass = new THREE.MeshBasicMaterial({ color: mix(night, lit, 0.72) });

  const side = new THREE.Shape();
  side.moveTo(-2.6, 0.5); side.lineTo(-2.5, -0.35); side.lineTo(1.2, -0.35); side.lineTo(2.1, -0.35);
  side.quadraticCurveTo(2.45, 0.1, 2.95, 0.86); side.lineTo(1.5, 0.76); side.lineTo(1.3, 0.5); side.lineTo(1.2, 0.5); side.closePath();
  const g = new THREE.ExtrudeGeometry(side, { depth: 1.1, bevelEnabled: false, curveSegments: 10 }).translate(0, 0, -0.55);
  const a = g.attributes.position; // draw the bow in to a point
  for (let i = 0; i < a.count; i++) {
    const x = a.getX(i);
    if (x > 1.2) a.setZ(i, a.getZ(i) * Math.max(0.05, 1 - ((x - 1.2) / 1.75) ** 1.5));
  }
  g.computeVertexNormals();
  add(ship, g, hullPaint);
  add(ship, new THREE.BoxGeometry(3.86, 0.05, 1.12), white, -0.64, 0.51, 0);
  add(ship, new RoundedBoxGeometry(1.75, 0.46, 0.94, 2, 0.04), white, 0.6, 0.76, 0);
  add(ship, new RoundedBoxGeometry(1.3, 0.38, 0.86, 2, 0.04), white, 0.76, 1.16, 0);
  add(ship, new RoundedBoxGeometry(0.82, 0.34, 0.98, 2, 0.04), white, 0.96, 1.5, 0);
  add(ship, new THREE.BoxGeometry(0.84, 0.12, 1.0), glass, 0.965, 1.54, 0);
  for (let i = 0; i < 6; i++) add(ship, new THREE.BoxGeometry(0.1, 0.09, 0.95), glass, -0.08 + i * 0.25, 0.8, 0);
  add(ship, new RoundedBoxGeometry(0.36, 0.5, 0.42, 2, 0.04), hullPaint, 0.22, 1.5, 0);
  add(ship, new THREE.CylinderGeometry(0.025, 0.04, 0.95, 8), grey, 0.86, 2.1, 0);
  add(ship, new THREE.BoxGeometry(0.42, 0.03, 0.03), grey, 0.86, 2.3, 0);
  add(ship, new THREE.SphereGeometry(0.035, 8, 6), lamp, 0.86, 2.6, 0);
  const dome = add(ship, new THREE.SphereGeometry(0.19, 20, 14), white, 1.22, 1.86, 0);
  add(ship, new THREE.CylinderGeometry(0.07, 0.09, 0.14, 10), grey, 1.22, 1.7, 0);
  // The A-frame over the stern, which lowers the ROV.
  for (const z of [-0.42, 0.42]) add(ship, new THREE.BoxGeometry(0.08, 1.2, 0.08), grey, -2.52, 1.05, z).rotation.z = 0.32;
  const beam = add(ship, new THREE.BoxGeometry(0.1, 0.1, 0.94), grey, -2.71, 1.62, 0);
  add(ship, new THREE.CylinderGeometry(0.2, 0.2, 0.5, 16).rotateX(Math.PI / 2), grey, -1.55, 0.74, 0);
  add(ship, new RoundedBoxGeometry(0.5, 0.3, 0.5, 2, 0.03), hullPaint, -0.85, 0.68, 0);
  return { ship, dome, beam };
}

function buildSatellite({ night, live, lit }: Palette): THREE.Group {
  const sat = new THREE.Group();
  const white = new THREE.MeshStandardMaterial({ color: mix(night, lit, 0.9), roughness: 0.5 });
  const cells = new THREE.MeshStandardMaterial({ color: mix(night, live, 0.55), roughness: 0.35, metalness: 0.3 });
  const line = new THREE.LineBasicMaterial({ color: mix(night, live, 0.95) });
  add(sat, new RoundedBoxGeometry(0.5, 0.62, 0.5, 3, 0.05), white);
  for (const s of [-1, 1]) {
    add(sat, new THREE.CylinderGeometry(0.02, 0.02, 0.3, 6).rotateZ(Math.PI / 2), white, s * 0.38, 0, 0);
    for (let i = 0; i < 3; i++) {
      const g = new THREE.BoxGeometry(0.4, 0.52, 0.02);
      add(sat, g, cells, s * (0.72 + i * 0.43), 0, 0).add(new THREE.LineSegments(new THREE.EdgesGeometry(g), line));
    }
  }
  const dish = add(sat, new THREE.SphereGeometry(0.27, 20, 8, 0, Math.PI * 2, 0, 1.1), white, 0, -0.52, 0.06);
  (dish.material as THREE.MeshStandardMaterial).side = THREE.DoubleSide;
  sat.rotation.set(0.3, -0.5, 0.26);
  return sat;
}

function buildRov({ night, live, lit }: Palette): THREE.Group {
  const rov = new THREE.Group();
  const float = new THREE.MeshStandardMaterial({ color: mix(live, lit, 0.3), roughness: 0.5 });
  const frame = new THREE.MeshStandardMaterial({ color: mix(night, lit, 0.5), roughness: 0.6 });
  const dark = new THREE.MeshStandardMaterial({ color: mix(night, lit, 0.24), roughness: 0.6 });
  add(rov, new RoundedBoxGeometry(1.5, 0.36, 0.84, 3, 0.1), float, 0, 0.36, 0);
  for (const z of [-0.36, 0.36]) {
    for (const x of [-0.62, 0.62]) add(rov, new THREE.BoxGeometry(0.07, 0.62, 0.07), frame, x, -0.06, z);
    add(rov, new THREE.BoxGeometry(1.5, 0.07, 0.09), frame, 0, -0.38, z);
  }
  add(rov, new RoundedBoxGeometry(0.9, 0.34, 0.5, 2, 0.05), dark, 0.08, -0.04, 0);
  add(rov, new THREE.CylinderGeometry(0.15, 0.15, 0.2, 14).rotateX(Math.PI / 2), dark, 0.4, -0.02, 0.36);
  for (const z of [-0.24, 0.24]) add(rov, new THREE.SphereGeometry(0.075, 12, 8), new THREE.MeshBasicMaterial({ color: lit }), -0.7, 0.06, z);
  // Its lights in the water: brightest at the lamp, gone by the far end.
  const cone = new THREE.ConeGeometry(0.95, 3.4, 40, 1, true).rotateZ(-Math.PI / 2).translate(-1.7, 0, 0);
  const beam = add(rov, cone, new THREE.ShaderMaterial({
    uniforms: { c: { value: mix(live, lit, 0.55) } },
    vertexShader: 'varying float d; void main(){ d = -position.x / 3.4; gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.); }',
    fragmentShader: 'uniform vec3 c; varying float d; void main(){ gl_FragColor = vec4(c, .2 * pow(1. - d, 1.6)); }',
    transparent: true, depthWrite: false, side: THREE.DoubleSide, blending: THREE.AdditiveBlending,
  }), -0.7, 0.04, 0);
  beam.rotation.z = 0.2;
  return rov;
}

export function ocean(colours: Palette): Place {
  const group = new THREE.Group();
  const { ship, dome, beam } = buildShip(colours);
  ship.rotation.y = 0.24;
  const satellite = buildSatellite(colours);
  const rov = buildRov(colours);
  rov.rotation.y = 0.35;
  group.add(ship, satellite, rov);
  const home = new THREE.Vector3();
  return {
    group, feed: seabed(colours), station: 'Research ship', machine: 'ROV', uplink: 'Satellite',
    views: [[-0.75, 0.1], [-0.2, 0.75], [0.7, 0.35], [0.85, -0.45], [0.1, -0.2]],
    read: (x, y) => [`Depth ${(412 - y * 0.6).toFixed(1)} m`, `Heading ${String(Math.round(87 - x * 35)).padStart(3, '0')}°`],
    arrange(v) {
      ship.scale.setScalar(v.beside ? 1 : 0.8);
      ship.position.set(0, 0.12, -2);
      rov.scale.setScalar(v.beside ? 0.92 : 0.74);
      home.copy(v.local(v.focus - (v.beside ? 150 : 34), v.height * 0.86, 0.6));
      satellite.scale.setScalar(v.beside ? 0.46 : 0.42);
      satellite.position.copy(v.local(v.beside ? v.focus + 105 : v.width * 0.2, v.height * (v.beside ? 0.2 : 0.32), 0));
    },
    step(t, x, y, push) {
      ship.rotation.z = Math.sin(t * 0.6) * 0.012;
      ship.position.y = 0.12 + Math.sin(t * 0.8) * 0.03;
      rov.position.set(home.x + x * 0.5, home.y + y * 0.3 + Math.sin(t * 0.7) * 0.04, home.z);
      rov.rotation.z = push * -0.07;
    },
    hops() {
      const hook = beam.getWorldPosition(new THREE.Vector3());
      const end = rov.localToWorld(new THREE.Vector3(0.1, 0.55, 0));
      hook.multiplyScalar(end.z / hook.z); // brought forward along the line of sight
      return [
        { from: end, to: hook, bend: [0.25, 0.1], radio: false },
        { from: dome.getWorldPosition(new THREE.Vector3()), to: satellite.localToWorld(new THREE.Vector3(0, -0.62, 0.06)), bend: [0.25, 0], radio: true },
      ];
    },
    entry: () => satellite.getWorldPosition(new THREE.Vector3()),
    marks: () => ({
      station: mark(ship.localToWorld(new THREE.Vector3(0, -0.12, 2)), 0, 0, 20),
      machine: mark(rov.getWorldPosition(new THREE.Vector3()), 1, 38),
      uplink: mark(satellite.getWorldPosition(new THREE.Vector3()), 1, 30, 18),
    }),
  };
}
