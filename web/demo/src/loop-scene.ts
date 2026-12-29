// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// The hero's scene: an operator's screen in the foreground, and far off to its
// left the research ship and the ROV it has lowered. Between them the public
// internet, a faint web of points, and one lit route through it. The screen shows a real render of what the ROV sees. The operator's
// stick leans, and the ROV moves on to its next viewpoint. Light runs along the
// route to the operator (video) and back (commands), and stops at no server. An illustration: nothing in
// it is measured.
import * as THREE from 'three';
import { RoundedBoxGeometry } from 'three/addons/geometries/RoundedBoxGeometry.js';

export interface LoopLabels { operator: HTMLElement; network: HTMLElement; link: HTMLElement; ship: HTMLElement; rov: HTMLElement }

const FAR = 40;          // distance to the ship, the ROV and the network
const NEAR = 9;          // distance to the operator's screen
const FOV = 30;
const HORIZON = 0.62;    // how far down the picture the horizon sits
const SEA = -1.7;        // sea level, below the eye

/** Resolves any CSS colour, tokens and color-mix() included, to a THREE.Color. */
function css(host: HTMLElement, value: string): THREE.Color {
  const probe = document.createElement('i');
  probe.style.color = value;
  host.append(probe);
  const c = document.createElement('canvas').getContext('2d', { willReadFrequently: true })!;
  c.fillStyle = getComputedStyle(probe).color;
  c.fillRect(0, 0, 1, 1);
  probe.remove();
  const [r, g, b] = c.getImageData(0, 0, 1, 1).data;
  return new THREE.Color().setRGB(r / 255, g / 255, b / 255, THREE.SRGBColorSpace);
}

/** Mixed as the eye sees it (sRGB), so 0.1 is a dark tone rather than a mid grey. */
function mix(a: THREE.Color, b: THREE.Color, k: number): THREE.Color {
  const A = a.clone().convertLinearToSRGB(), B = b.clone().convertLinearToSRGB();
  return A.lerp(B, k).convertSRGBToLinear();
}

function add(to: THREE.Object3D, g: THREE.BufferGeometry, m: THREE.Material, x = 0, y = 0, z = 0): THREE.Mesh {
  const mesh = new THREE.Mesh(g, m);
  mesh.position.set(x, y, z);
  to.add(mesh);
  return mesh;
}

function randomiser(seed: number): () => number {
  return () => (seed = (seed * 16807) % 2147483647) / 2147483647;
}

interface Palette { night: THREE.Color; live: THREE.Color; lit: THREE.Color; sand: THREE.Color }

// ── what the ROV sees: a vent on the seabed, in its own lights ──
function seabed({ night, live, lit, sand }: Palette) {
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

export function mountLoopScene(host: HTMLElement, labels: LoopLabels): void {
  const colours: Palette = {
    night: css(host, 'var(--night)'), live: css(host, 'var(--live)'),
    lit: css(host, 'var(--seyd-on-scrim)'),
    sand: css(host, 'color-mix(in srgb, var(--seyd-amber) 45%, var(--seyd-on-scrim))'),
  };
  const { night, live, lit } = colours;
  const renderer = new THREE.WebGLRenderer({ antialias: true, powerPreference: 'low-power' });
  renderer.setPixelRatio(Math.min(devicePixelRatio, 1.75));
  host.prepend(renderer.domElement);
  const scene = new THREE.Scene();
  scene.background = night;
  const eye = new THREE.PerspectiveCamera(FOV, 1, 0.1, 400);
  scene.add(new THREE.HemisphereLight(mix(live, lit, 0.7), night, 1.3));
  const moon = new THREE.DirectionalLight(lit, 2.4);
  moon.position.set(-6, 9, 10);
  scene.add(moon);

  // ── sky, sea, and the sea cut open so the ROV shows ──
  const time = { value: 0 };
  const wave = 'uniform float t; float wave(vec2 p){ return .05*sin(p.x*1.1+t*.8)+.035*sin(p.x*2.3-t*1.1+p.y)+.03*sin(p.y*1.7+t*.6); }';
  const project = 'gl_Position = projectionMatrix * viewMatrix * vec4(w, 1.);';
  const tone = '\n#include <colorspace_fragment>\n';
  const sky = add(scene, new THREE.PlaneGeometry(900, 200), new THREE.ShaderMaterial({
    uniforms: { a: { value: night }, b: { value: mix(night, live, 0.44) } },
    vertexShader: `varying float h; void main(){ vec4 w = modelMatrix * vec4(position, 1.); h = w.y; gl_Position = projectionMatrix * viewMatrix * w; }`,
    fragmentShader: `uniform vec3 a, b; varying float h; void main(){ gl_FragColor = vec4(mix(b, a, 1. - exp(-max(h, 0.) / 15.)), 1.);${tone}}`,
  }), 0, 90, -300);
  sky.renderOrder = -2;
  add(scene, new THREE.PlaneGeometry(500, 260, 1, 1).rotateX(-Math.PI / 2), new THREE.ShaderMaterial({
    uniforms: { t: time, a: { value: mix(night, live, 0.13) }, b: { value: mix(night, live, 0.44) }, l: { value: mix(live, lit, 0.4) } },
    vertexShader: `varying vec3 w; void main(){ w = (modelMatrix * vec4(position, 1.)).xyz; ${project} }`,
    fragmentShader: `${wave} uniform vec3 a, b, l; varying vec3 w; void main(){
      float d = clamp((-w.z - ${FAR}.) / 220., 0., 1.);
      float g = smoothstep(.055, .1, wave(vec2(w.x, w.z * 2.2))) * (1. - smoothstep(0., .22, d));
      gl_FragColor = vec4(mix(mix(a, b, sqrt(d)), l, g * .16), 1.);${tone}}`,
  }), 0, SEA, -FAR - 130);
  add(scene, new THREE.PlaneGeometry(200, 14, 900, 1).translate(0, -7, 0), new THREE.ShaderMaterial({
    uniforms: { t: time, a: { value: night }, b: { value: mix(night, live, 0.36) }, l: { value: mix(live, lit, 0.35) } },
    vertexShader: `${wave} varying float y; void main(){ vec3 w = (modelMatrix * vec4(position, 1.)).xyz; y = -position.y; if (position.y > -.1) w.y += wave(w.xz); ${project} }`,
    fragmentShader: `uniform vec3 a, b, l; varying float y; void main(){
      vec3 c = mix(b, a, 1. - exp(-y / 2.6));
      gl_FragColor = vec4(mix(c, l, .75 * (1. - smoothstep(.02, .07, y))), 1.);${tone}}`,
  }), 0, SEA, -FAR);
  const bed = new THREE.Shape();
  bed.moveTo(-100, -12);
  for (let x = -100; x <= 100; x += 0.5) bed.lineTo(x, 0.35 * Math.sin(x * 0.42) + 0.16 * Math.sin(x * 1.3 + 1) + 0.05 * Math.sin(x * 4.1));
  bed.lineTo(100, -12);
  const floor = add(scene, new THREE.ShapeGeometry(bed), new THREE.MeshBasicMaterial({ color: mix(night, live, 0.17) }), 0, 0, -FAR + 0.05);

  const { ship, dome, beam } = buildShip(colours);
  ship.rotation.y = 0.24;
  const satellite = buildSatellite(colours);
  const rov = buildRov(colours);
  rov.rotation.y = 0.35;
  scene.add(ship, satellite, rov);

  // ── the link: one line, light running both ways along it ──
  const link = (from: number, to: number): THREE.Mesh<THREE.BufferGeometry, THREE.ShaderMaterial> => {
    const m = new THREE.Mesh(new THREE.BufferGeometry(), new THREE.ShaderMaterial({
      uniforms: { t: time, r: { value: new THREE.Vector2(from, to) }, v: { value: live }, c: { value: lit } },
      vertexShader: 'varying float u; uniform vec2 r; void main(){ u = mix(r.x, r.y, uv.x); gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.); }',
      fragmentShader: `uniform float t; uniform vec3 v, c; varying float u; void main(){
        float out_ = exp(-9. * fract(t * .3 - u)), back = exp(-34. * fract(t * .3 + u + .45));
        gl_FragColor = vec4(mix(v, c, clamp(back * 1.4 + out_ * .25, 0., 1.)), .62 + .38 * max(out_, back));${tone}}`,
      transparent: true, depthWrite: false,
    }));
    m.frustumCulled = false;
    scene.add(m);
    return m;
  };
  const tether = link(0, 0.2), up = link(0.2, 0.5);
  const hops = [link(0.5, 0.68), link(0.68, 0.84), link(0.84, 1)];
  let thick = 0.03;
  const draught = (m: THREE.Mesh, a: THREE.Vector3, b: THREE.Vector3, bend: THREE.Vector3, n: number): void => {
    m.geometry.dispose();
    m.geometry = new THREE.TubeGeometry(new THREE.QuadraticBezierCurve3(a, a.clone().lerp(b, 0.5).add(bend), b), n, thick, 6);
  };

  // ── the public internet: dim points and threads, and the ones on the route lit ──
  const disc = document.createElement('canvas');
  disc.width = disc.height = 32;
  const pen = disc.getContext('2d')!;
  pen.fillStyle = 'white';
  pen.arc(16, 16, 14, 0, Math.PI * 2);
  pen.fill();
  const round = new THREE.CanvasTexture(disc);
  const points = (color: THREE.Color, px: number, opacity: number): THREE.Points => {
    const m = new THREE.Points(new THREE.BufferGeometry(), new THREE.PointsMaterial({
      map: round, color, size: px, sizeAttenuation: false, transparent: true, opacity, depthWrite: false }));
    m.frustumCulled = false;
    scene.add(m);
    return m;
  };
  const web = points(mix(live, lit, 0.35), 4.5, 0.5);
  const onRoute = points(lit, 7, 1);
  const threads = new THREE.LineSegments(new THREE.BufferGeometry(), new THREE.LineBasicMaterial({ color: live, transparent: true, opacity: 0.2, depthWrite: false }));
  threads.frustumCulled = false;
  scene.add(threads);
  const refill = (o: THREE.Points | THREE.LineSegments, v: THREE.Vector3[]): void => {
    o.geometry.dispose();
    o.geometry = new THREE.BufferGeometry().setFromPoints(v);
  };
  /** Scatters points evenly over a box of page pixels and joins near neighbours. */
  const spread = (x0: number, x1: number, y0: number, y1: number, route: THREE.Vector3[]): void => {
    const rnd = randomiser(23);
    const rows = 3, cols = Math.max(4, Math.min(8, Math.round((x1 - x0) / 90)));
    const free: THREE.Vector3[] = [];
    for (let r = 0; r < rows; r++) for (let c = 0; c < cols; c++) {
      const v = at(x0 + ((c + 0.2 + rnd() * 0.6) / cols) * (x1 - x0), y0 + ((r + 0.15 + rnd() * 0.7) / rows) * (y1 - y0), FAR + 0.4);
      if (route.every((q) => q.distanceTo(v) > 0.9)) free.push(v);
    }
    const all = [...free, ...route], joined = new Set<string>(), lines: THREE.Vector3[] = [];
    all.forEach((v, i) => {
      const near = all.map((q, k) => ({ k, d: q.distanceTo(v) })).filter((n) => n.k !== i).sort((m, n) => m.d - n.d).slice(0, 3);
      for (const { k } of near) {
        const id = `${Math.min(i, k)}-${Math.max(i, k)}`;
        if (!joined.has(id)) { joined.add(id); lines.push(v, all[k]); }
      }
    });
    refill(web, free);
    refill(threads, lines);
  };

  // ── the operator's desk, in the foreground ──
  const feed = seabed(colours);
  const target = new THREE.WebGLRenderTarget(1024, 576, { samples: 4 });
  const desk = new THREE.Group();
  scene.add(desk);
  const casing = new THREE.MeshStandardMaterial({ color: mix(night, lit, 0.2), roughness: 0.5 });
  const top = new THREE.MeshStandardMaterial({ color: mix(night, lit, 0.13), roughness: 0.7 });
  const monitor = new THREE.Group();
  monitor.rotation.y = -0.2;
  desk.add(monitor);
  add(monitor, new RoundedBoxGeometry(3.68, 2.13, 0.12, 4, 0.05), casing, 0, 0, -0.07);
  add(monitor, new THREE.PlaneGeometry(3.56, 2.0025), new THREE.MeshBasicMaterial({ map: target.texture, toneMapped: false }), 0, 0, 0.002);
  add(monitor, new RoundedBoxGeometry(0.34, 0.8, 0.1, 3, 0.03), casing, 0, -1.3, -0.16);
  add(monitor, new RoundedBoxGeometry(1.2, 0.05, 0.62, 3, 0.02), casing, 0, -1.62, -0.05);
  add(desk, new RoundedBoxGeometry(7.4, 0.1, 2.6, 3, 0.04), top, 1.5, -1.71, 0.55);
  add(desk, new THREE.BoxGeometry(7.2, 4, 2.4), new THREE.MeshStandardMaterial({ color: mix(night, lit, 0.05), roughness: 0.9 }), 1.5, -3.76, 0.55);
  const glow = new THREE.PointLight(live, 5, 5, 1.6);
  glow.position.set(-0.1, -0.7, 1);
  desk.add(glow);
  // The stick, which leans the way the ROV is sent.
  const pad = new THREE.Group();
  pad.position.set(-0.75, -1.66, 1.25);
  desk.add(pad);
  add(pad, new RoundedBoxGeometry(0.78, 0.16, 0.56, 4, 0.06), casing, 0, 0.08, 0);
  add(pad, new THREE.CylinderGeometry(0.15, 0.18, 0.07, 28), top, 0, 0.18, 0);
  const stick = new THREE.Group();
  stick.position.y = 0.19;
  pad.add(stick);
  const grip = new THREE.MeshStandardMaterial({ color: mix(night, lit, 0.42), roughness: 0.45 });
  add(stick, new THREE.CylinderGeometry(0.035, 0.05, 0.22, 14), grip, 0, 0.1, 0);
  add(stick, new THREE.CapsuleGeometry(0.075, 0.22, 6, 18), grip, 0, 0.32, 0);
  add(stick, new THREE.SphereGeometry(0.03, 12, 8), new THREE.MeshBasicMaterial({ color: live }), 0, 0.45, 0.055);

  // What the operator reads off the picture; it follows the ROV in the scene.
  const plate = document.createElement('canvas');
  plate.width = 1024; plate.height = 576;
  const ink = plate.getContext('2d')!;
  const face = getComputedStyle(host).getPropertyValue('--seyd-font-body') || 'sans-serif';
  const plateMap = new THREE.CanvasTexture(plate);
  plateMap.colorSpace = THREE.SRGBColorSpace;
  add(monitor, new THREE.PlaneGeometry(3.56, 2.0025), new THREE.MeshBasicMaterial({ map: plateMap, transparent: true, toneMapped: false }), 0, 0, 0.006);
  const annotate = (depth: number, heading: number): void => {
    ink.clearRect(0, 0, 1024, 576);
    ink.strokeStyle = ink.fillStyle = `#${lit.getHexString()}`;
    ink.lineWidth = 2;
    ink.globalAlpha = 0.6;
    ink.beginPath();
    for (const s of [-1, 1]) { ink.moveTo(512 + s * 16, 288); ink.lineTo(512 + s * 44, 288); }
    ink.stroke();
    ink.globalAlpha = 0.95;
    ink.font = `500 27px ${face}`;
    ink.textAlign = 'left';
    ink.fillText(`Depth ${depth.toFixed(1)} m`, 36, 536);
    ink.textAlign = 'right';
    ink.fillText(`Heading ${String(Math.round(heading)).padStart(3, '0')}°`, 988, 536);
    plateMap.needsUpdate = true;
  };

  // ── layout: placed in page pixels, so the scene keeps clear of the text ──
  const rovHome = new THREE.Vector3(), peak = new THREE.Vector3(), inWeb = new THREE.Vector3();
  let W = 1, H = 1;
  const at = (px: number, py: number, d: number): THREE.Vector3 => {
    const unit = H / (2 * d * Math.tan((FOV / 2) * (Math.PI / 180)));
    return new THREE.Vector3((px - W / 2) / unit, (HORIZON * H - py) / unit, -d);
  };
  /** Whether the scene lies behind the text, rather than below it. */
  const beside = (): boolean => W > 1040;
  function layout(): void {
    W = host.clientWidth; H = host.clientHeight;
    renderer.setSize(W, H);
    eye.aspect = W / H;
    eye.setViewOffset(W, H, 0, (0.5 - HORIZON) * H, W, H);
    eye.updateProjectionMatrix();
    const left = Math.max(20, (W - 1200) / 2);
    const wide = beside() ? Math.min(590, W - left - 750) : Math.min(W * 0.6, 350);
    const cx = beside() ? left + 700 + wide / 2 : W - wide / 2 - Math.max(14, W * 0.035);
    const shipX = beside() ? left + 520 : W * 0.23;
    const cy = H * (beside() ? 0.44 : 0.5);
    desk.position.copy(at(cx, cy, NEAR));
    desk.scale.setScalar((at(cx + wide, cy, NEAR).x - desk.position.x) / 3.68);
    const small = beside() ? 1 : 0.8;
    ship.scale.setScalar(small);
    ship.position.set(at(shipX, 0, FAR + 2).x, SEA + 0.12, -FAR - 2);
    rov.scale.setScalar(0.92 * small);
    rovHome.copy(at(shipX - (beside() ? 150 : 34), H * 0.86, FAR - 0.6));
    floor.position.y = at(0, H * 0.965, FAR).y;
    satellite.scale.setScalar(beside() ? 0.46 : 0.42);
    const first = beside() ? left + 625 : W * 0.2;
    satellite.position.copy(at(first, H * (beside() ? 0.2 : 0.32), FAR));
    thick = at(W / 2 + (beside() ? 0.95 : 0.7), 0, FAR).x;
    scene.updateMatrixWorld(true);
    const dish = satellite.localToWorld(new THREE.Vector3(0, -0.62, 0.06));
    draught(up, dome.getWorldPosition(new THREE.Vector3()), dish, new THREE.Vector3(0.25, 0, 0), 48);
    // Point to point across the web; it ends behind the screen, which hides the join.
    const right = cx + wide / 2;
    peak.copy(at(first + (right - first) * 0.33, H * (beside() ? 0.115 : 0.21), FAR));
    const last = at(cx + wide * (beside() ? 0.04 : 0.3), H * (beside() ? 0.165 : 0.24), FAR);
    const route = [satellite.position.clone(), peak, last, at(cx + wide * (beside() ? 0.12 : 0.36), cy, FAR)];
    hops.forEach((m, i) => draught(m, route[i], route[i + 1], new THREE.Vector3(), 1));
    refill(onRoute, [peak, last]);
    spread(beside() ? first - 20 : 8, beside() ? Math.min(W, right + 60) : W - 8, H * 0.03, cy - wide * 0.3 - 26, route.slice(0, 3));
    inWeb.copy(at(cx + wide * 0.24, H * 0.05, FAR));
  }
  const put = (el: HTMLElement, p: THREE.Vector3): void => {
    const v = p.clone().project(eye);
    const x = Math.max(12, Math.min(((v.x + 1) / 2) * W, W - el.offsetWidth - 12));
    el.style.transform = `translate(${x}px, ${((1 - v.y) / 2) * H}px)`;
  };

  // ── the dive: from one viewpoint of the vent to the next, with a pause at each ──
  const VIEWS = [[-0.75, 0.1], [-0.2, 0.75], [0.7, 0.35], [0.85, -0.45], [0.1, -0.2]].map(([x, y]) => new THREE.Vector2(x, y));
  const LEG = 7; // seconds
  const now = VIEWS[0].clone();
  let clock = 0, nextShot = 0, nextPlate = 0;

  function step(dt: number): void {
    clock += dt;
    time.value = clock;
    const push = VIEWS[Math.floor(clock / LEG) % VIEWS.length].clone().sub(now);
    const lean = Math.min(1, dt * 4);
    stick.rotation.z += (-push.x * 0.34 - stick.rotation.z) * lean;
    stick.rotation.x += (-push.y * 0.26 - stick.rotation.x) * lean;
    // The ROV answers the stick, so it starts after it and eases in and out.
    now.x -= stick.rotation.z * dt * 2;
    now.y -= stick.rotation.x * dt * 2.6;
    ship.rotation.z = Math.sin(clock * 0.6) * 0.012;
    ship.position.y = SEA + 0.12 + Math.sin(clock * 0.8) * 0.03;
    rov.position.set(rovHome.x + now.x * 0.5, rovHome.y + now.y * 0.3 + Math.sin(clock * 0.7) * 0.04, rovHome.z);
    rov.rotation.z = push.x * -0.07;
    scene.updateMatrixWorld(true);
    const hook = beam.getWorldPosition(new THREE.Vector3());
    hook.multiplyScalar(rov.position.z / hook.z); // brought forward along the line of sight
    draught(tether, rov.localToWorld(new THREE.Vector3(0.1, 0.55, 0)), hook, new THREE.Vector3(0.25, 0.1, 0), 20);
    feed.step(clock, now.x, now.y);
  }

  function draw(): void {
    if (clock >= nextShot) { // the ROV's camera, at a camera's pace
      nextShot = clock + 1 / 30;
      renderer.setRenderTarget(target);
      renderer.render(feed.scene, feed.camera);
      renderer.setRenderTarget(null);
    }
    if (clock >= nextPlate) { nextPlate = clock + 0.2; annotate(412 - now.y * 0.6, 87 - now.x * 35); }
    renderer.render(scene, eye);
    put(labels.operator, monitor.localToWorld(new THREE.Vector3(beside() ? -1.2 : -0.9, 1.07, 0)));
    put(labels.network, inWeb);
    put(labels.link, peak);
    put(labels.ship, new THREE.Vector3(ship.position.x, SEA, -FAR));
    put(labels.rov, rov.position);
  }

  layout();
  clock = 4; // start with light on the line
  step(0);
  draw();
  host.classList.add('ready');

  const still = matchMedia('(prefers-reduced-motion: reduce)');
  let visible = true, last = 0, raf = 0;
  const tick = (t: number): void => {
    raf = 0;
    step(Math.min(0.05, (t - last) / 1000 || 0));
    last = t;
    draw();
    run();
  };
  const run = (): void => { if (!raf && visible && !document.hidden && !still.matches) raf = requestAnimationFrame(tick); };
  const wake = (): void => { last = performance.now(); run(); };
  new ResizeObserver(() => { layout(); step(0); draw(); }).observe(host);
  new IntersectionObserver(([e]) => { visible = e.isIntersecting; if (visible) wake(); }).observe(host);
  document.addEventListener('visibilitychange', wake);
  still.addEventListener('change', wake);
}
