// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// A wind turbine, stopped, with a drone going over its blades. Radio to the
// crew's van, and the wind farm's own fibre from there.
import * as THREE from 'three';
import { RoundedBoxGeometry } from 'three/addons/geometries/RoundedBoxGeometry.js';
import { add, drawn, dusk, flat, hills, LAND, mark, mix, paint, spot, type Feed, type Palette, type Place } from './kit';

/** A tapered, twisted blade along +y from the hub, with room on it for a texture. */
function blade(length: number, root: number, tip: number, rows: number): THREE.BufferGeometry {
  const around = 28, pos: number[] = [], uv: number[] = [], index: number[] = [];
  for (let i = 0; i <= rows; i++) {
    const u = i / rows, chord = u < 0.12 ? root * (0.55 + (u / 0.12) * 0.45) : root + (tip - root) * ((u - 0.12) / 0.88) ** 0.8;
    const twist = 0.35 * (1 - u) ** 2, thick = chord * (0.3 - 0.16 * u);
    for (let j = 0; j <= around; j++) {
      const a = (j / around) * Math.PI * 2;
      // Round in front, drawn out to an edge behind.
      const x = Math.cos(a) * chord * 0.5 + chord * 0.16, z = Math.sin(a) * thick * 0.5 * (Math.cos(a) > 0 ? 1 - 0.75 * Math.cos(a) : 1);
      pos.push(x * Math.cos(twist) - z * Math.sin(twist), u * length, x * Math.sin(twist) + z * Math.cos(twist));
      uv.push(u, j / around);
      if (i < rows && j < around) {
        const k = i * (around + 1) + j;
        index.push(k, k + around + 1, k + 1, k + 1, k + around + 1, k + around + 2);
      }
    }
  }
  const g = new THREE.BufferGeometry();
  g.setAttribute('position', new THREE.Float32BufferAttribute(pos, 3));
  g.setAttribute('uv', new THREE.Float32BufferAttribute(uv, 2));
  g.setIndex(index);
  g.computeVertexNormals();
  return g;
}

function turbine(white: THREE.Material, tall: number, r: number): THREE.Group {
  const t = new THREE.Group();
  add(t, new THREE.CylinderGeometry(tall * 0.017, tall * 0.032, tall, 24), white, 0, tall / 2, 0);
  add(t, new RoundedBoxGeometry(r * 0.17, r * 0.17, r * 0.42, 3, r * 0.04), white, 0, tall + r * 0.04, -r * 0.05);
  const rotor = new THREE.Group();
  rotor.position.set(0, tall + r * 0.04, r * 0.22);
  add(rotor, new THREE.SphereGeometry(r * 0.09, 20, 14), white).scale.z = 1.4;
  const g = blade(r, r * 0.13, r * 0.03, 24);
  for (let i = 0; i < 3; i++) add(rotor, g, white).rotation.z = Math.PI + (i * Math.PI * 2) / 3;
  t.add(rotor);
  return t;
}

function drone({ night, live, lit }: Palette): { body: THREE.Group; blades: THREE.Mesh[] } {
  const body = new THREE.Group(), blades: THREE.Mesh[] = [];
  const dark = paint(mix(night, lit, 0.42), 0.5), shell = paint(mix(live, lit, 0.45), 0.5);
  add(body, new RoundedBoxGeometry(0.5, 0.17, 0.32, 3, 0.07), shell);
  const blur = new THREE.MeshBasicMaterial({ color: lit, transparent: true, opacity: 0.3, side: THREE.DoubleSide, depthWrite: false });
  for (const x of [-1, 1]) for (const z of [-1, 1]) {
    const arm = add(body, new THREE.CylinderGeometry(0.025, 0.035, 0.5, 8).rotateZ(Math.PI / 2), dark, x * 0.36, 0.05, z * 0.2);
    arm.rotation.y = -x * z * 0.6;
    add(body, new THREE.CylinderGeometry(0.04, 0.045, 0.13, 10), dark, x * 0.55, 0.1, z * 0.32);
    blades.push(add(body, new THREE.CylinderGeometry(0.27, 0.27, 0.012, 28), blur, x * 0.55, 0.18, z * 0.32));
  }
  add(body, new THREE.SphereGeometry(0.09, 14, 10), dark, 0.24, -0.11, 0);
  add(body, new THREE.SphereGeometry(0.04, 10, 8), flat(lit), 0.31, -0.11, 0);
  for (const z of [-0.13, 0.13]) add(body, new THREE.BoxGeometry(0.44, 0.02, 0.02), dark, 0, -0.24, z);
  return { body, blades };
}

/** The drone's picture: a blade up close, and what the weather has done to its front edge. */
function close(colours: Palette): Feed {
  const { night, live, lit, sand } = colours;
  const scene = new THREE.Scene(), camera = new THREE.PerspectiveCamera(46, 16 / 9, 0.05, 400);
  scene.background = dusk(colours);
  const air = mix(mix(night, live, 0.6), lit, 0.08);
  scene.fog = new THREE.Fog(air, 20, 190);
  scene.add(new THREE.HemisphereLight(mix(live, lit, 0.75), mix(night, live, 0.4), 1.7));
  const sun = new THREE.DirectionalLight(mix(sand, lit, 0.4), 2.6);
  sun.position.set(-5, 6, 7);
  scene.add(sun);
  const hex = (k: THREE.Color): string => `#${k.getHexString()}`;
  // Along x: the length of the blade. Along y: round it, with the front edge in the middle.
  const skin = drawn(2048, 512, (c) => {
    c.fillStyle = hex(mix(night, lit, 0.94));
    c.fillRect(0, 0, 2048, 512);
    c.fillStyle = hex(mix(night, lit, 0.86));
    for (let x = 0; x < 2048; x += 256) c.fillRect(x, 0, 2, 512);
    let s = 7;
    const rnd = (): number => (s = (s * 16807) % 2147483647) / 2147483647;
    for (let i = 0; i < 260; i++) { // dirt, drawn back from the edge by the wind
      c.globalAlpha = 0.02 + rnd() * 0.05;
      c.fillStyle = hex(mix(night, sand, 0.4));
      const x = rnd() * 2048, side = rnd() < 0.5 ? -1 : 1;
      c.fillRect(x, 256, 1 + rnd() * 5, side * (30 + rnd() * 130));
    }
    c.globalAlpha = 1;
    for (let i = 0; i < 520; i++) { // pits worn by rain, thickest in two places
      const x = rnd() < 0.7 ? (rnd() < 0.5 ? 860 : 1330) + (rnd() + rnd() - 1) * 190 : rnd() * 2048;
      c.fillStyle = hex(mix(night, sand, 0.25 + rnd() * 0.45));
      c.beginPath();
      c.ellipse(x, 256 + (rnd() + rnd() - 1) * 30, 1.5 + rnd() * 6, 1 + rnd() * 3, 0, 0, 7);
      c.fill();
    }
    c.strokeStyle = hex(mix(night, sand, 0.2)); // and one crack
    c.lineWidth = 3;
    c.beginPath();
    c.moveTo(1085, 236);
    for (let i = 1; i < 12; i++) c.lineTo(1085 + i * 5 + rnd() * 10, 236 - i * 9);
    c.stroke();
  });
  skin.anisotropy = 8;
  const long = add(scene, blade(18, 1.9, 1.1, 90), new THREE.MeshStandardMaterial({ map: skin, roughness: 0.42 }));
  long.rotation.set(0, Math.PI * 0.62, -Math.PI / 2, 'ZYX');
  long.position.set(-9, 0, 0);

  const white = paint(mix(night, lit, 0.9), 0.6);
  const land = add(scene, new THREE.PlaneGeometry(900, 500).rotateX(-Math.PI / 2), paint(mix(night, live, 0.36), 1), 0, -42, -160);
  land.renderOrder = -1;
  [[1.2, 0.34, 12], [4.1, 0.44, 20]].forEach(([seed, k, tall], i) => {
    const h = hills(seed, 420, tall, new THREE.MeshBasicMaterial({ color: mix(night, live, k), fog: false }));
    h.position.set(i * 30, -42, -150 - i * 40);
    scene.add(h);
  });
  const others: THREE.Object3D[] = [];
  for (const [x, z] of [[-34, -70], [-8, -105], [30, -84], [62, -125], [-70, -120]]) {
    const t = turbine(white, 40, 18);
    t.position.set(x, -42, z);
    t.rotation.y = 0.3;
    scene.add(t);
    others.push(t.children[2]);
  }
  return {
    scene, camera,
    step(t, x, y) {
      camera.position.set(x * 3.4 + Math.sin(t * 0.5) * 0.04, 0.85 + y * 0.7 + Math.sin(t * 0.8) * 0.04, 4.1 + Math.sin(t * 0.3) * 0.1);
      camera.lookAt(x * 3.4 + 0.35, 0.02 + y * 0.12, 0);
      camera.rotateZ(Math.sin(t * 0.6) * 0.01 - 0.05);
      others.forEach((r, i) => { r.rotation.z = t * 0.9 + i; });
    },
  };
}

export function wind(colours: Palette): Place {
  const { night, live, lit } = colours;
  const group = new THREE.Group();
  const white = paint(mix(night, lit, 0.92), 0.55), dark = paint(mix(night, lit, 0.3), 0.7), green = paint(mix(live, lit, 0.12), 0.55);
  const T = new THREE.Vector3(2.15, LAND, -1.4);
  const near = turbine(white, 7.5, 2.5);
  near.position.copy(T);
  near.rotation.y = 0.18;
  group.add(near);
  add(group, new THREE.CylinderGeometry(0.62, 0.7, 0.12, 28), dark, T.x, LAND + 0.05, T.z);
  const far: THREE.Object3D[] = [];
  for (const [x, z, k] of [[-13, -46, 0.95], [-4, -62, 1], [7, -50, 1], [13, -44, 0.9], [11, -74, 1.1]]) {
    const t = turbine(paint(mix(night, lit, 0.55), 0.8), 6 * k, 2.6 * k);
    t.position.set(x, LAND + 0.4, z);
    t.rotation.y = 0.3;
    group.add(t);
    far.push(t.children[2]);
  }
  for (const [seed, wide, tall, z, k] of [[2, 70, 3.4, -78, 0.27], [5.5, 60, 1.7, -56, 0.2]]) {
    const h = hills(seed, wide, tall, flat(mix(night, live, k)));
    h.position.set(4, LAND, z);
    group.add(h);
  }
  // The crew's van, with the drone's antenna on its roof.
  const van = new THREE.Group();
  van.position.set(-1.9, LAND, -0.7);
  van.rotation.y = 0.2;
  add(van, new RoundedBoxGeometry(1.55, 0.74, 0.78, 3, 0.09), white, -0.2, 0.58, 0);
  add(van, new RoundedBoxGeometry(0.62, 0.46, 0.76, 3, 0.09), white, 0.78, 0.44, 0);
  add(van, new THREE.BoxGeometry(0.28, 0.24, 0.79), dark, 0.62, 0.72, 0);
  add(van, new THREE.BoxGeometry(1.57, 0.1, 0.79), green, -0.2, 0.46, 0);
  for (const x of [-0.6, 0.7]) add(van, new THREE.CylinderGeometry(0.19, 0.19, 0.84, 18).rotateX(Math.PI / 2), dark, x, 0.19, 0);
  add(van, new THREE.CylinderGeometry(0.022, 0.022, 0.8, 8), dark, -0.6, 1.3, 0);
  add(van, new RoundedBoxGeometry(0.1, 0.26, 0.16, 2, 0.03), green, -0.6, 1.75, 0);
  group.add(van);
  // Where the farm's fibre comes up again: a small hut on the way out.
  const hut = new THREE.Group();
  hut.position.set(4.05, LAND, -2.6);
  add(hut, new RoundedBoxGeometry(0.9, 0.8, 0.8, 2, 0.04), white, 0, 0.4, 0);
  add(hut, new THREE.BoxGeometry(1.04, 0.08, 0.94), dark, 0, 0.84, 0);
  add(hut, new THREE.BoxGeometry(0.26, 0.5, 0.02), green, -0.12, 0.28, 0.41);
  group.add(hut);

  const { body, blades } = drone(colours);
  group.add(body);
  const light = add(body, new THREE.ConeGeometry(0.5, 1.5, 30, 1, true).rotateZ(Math.PI / 2).translate(0.75, 0, 0), new THREE.ShaderMaterial({
    uniforms: { c: { value: mix(live, lit, 0.6) } },
    vertexShader: 'varying float d; void main(){ d = position.x / 1.5; gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.); }',
    fragmentShader: 'uniform vec3 c; varying float d; void main(){ gl_FragColor = vec4(c, .3 * (1. - d)); }',
    transparent: true, depthWrite: false, side: THREE.DoubleSide, blending: THREE.AdditiveBlending,
  }), 0.3, -0.11, 0);
  light.rotation.z = -0.06;
  return {
    group, feed: close(colours), station: 'Service van', machine: 'Drone', uplink: 'Fibre',
    views: [[-0.8, 0.2], [-0.15, -0.25], [0.12, 0.5], [0.75, -0.1], [0.3, 0.7]],
    read: (x, y) => [`Height ${(64 - x * 9 + y).toFixed(1)} m`, `Blade 2, ${(21 + x * 9).toFixed(1)} m from hub`],
    arrange(v) { group.scale.setScalar(v.beside ? 1 : 0.86); },
    step(t, x, y, push) {
      body.position.set(0.8 + Math.sin(t * 0.6) * 0.03, T.y + 6.1 - x * 0.85 + Math.sin(t * 1.1) * 0.04, T.z + 0.75 + y * 0.1);
      body.rotation.set(0, 0.15, push * 0.08);
      for (const b of blades) b.rotation.y = t * 30;
      far.forEach((r, i) => { r.rotation.z = t * 0.8 + i * 1.3; });
    },
    hops() {
      const hutTop = spot(hut, 0, 0.88, 0), low = LAND - 1.15, axle = spot(van, -0.6, 0.2, 0.45), drop = spot(group, 0, low, 0.12);
      drop.x = axle.x;
      return [
        { from: spot(body, 0, -0.2, 0), to: spot(van, -0.6, 1.88, 0), bend: [-0.5, 0.2], radio: true },
        { from: axle, to: drop, radio: false },
        { from: drop, to: spot(group, 3.95, low, 0.12), radio: false },
        { from: spot(group, 3.95, low, 0.12), to: hutTop, radio: false },
      ];
    },
    marks: () => ({
      station: mark(spot(van, -0.6, 0, 0.6), -1, 12, 20),
      machine: mark(spot(body), -1, 32),
      uplink: mark(spot(group, 1, LAND - 1.15, 0.12), 0, 0, 17),
    }),
  };
}
