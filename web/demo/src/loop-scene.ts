// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// The hero's scene. An operator's desk stands still in the foreground, and the
// world goes past behind it: the same desk reaches a robot under the sea, one at
// a wind turbine, some in a city and one in a wetland (places/). The ground is
// one strip, cut open towards us, which joins up with itself. At each place the
// link is drawn anew, in the way that place has: satellite, fibre, 5G or a radio
// link. Then it crosses the public internet, a faint web of points, and stops at
// no server. The screen shows a real render of what that robot sees, and the
// stick leans before the robot moves. An illustration: nothing in it is measured.
import * as THREE from 'three';
import { RoundedBoxGeometry } from 'three/addons/geometries/RoundedBoxGeometry.js';
import { add, LAND, mark, mix, randomiser, type Hop, type Mark, type Palette, type Place, type View } from './places/kit';
import { ocean } from './places/ocean';
import { wind } from './places/wind';
import { city } from './places/city';
import { wetland } from './places/wetland';

export interface LoopLabels { operator: HTMLElement; network: HTMLElement; link: HTMLElement; uplink: HTMLElement; station: HTMLElement; machine: HTMLElement }

const PLACES = [ocean, wind, city, wetland];
const FAR = 40;          // distance to the places and the network
const NEAR = 9;          // distance to the operator's screen
const FOV = 30;
const HORIZON = 0.62;    // how far down the picture the horizon sits
const SEA = -1.7;        // sea level, below the eye
const LIFT = 2.9;        // how much higher the eye goes over land
const SPAN = 64;         // from one place to the next
const ROUND = SPAN * PLACES.length;
const STAY = 16;         // seconds at each place
const LEG = 5;           // seconds between two moves of the robot
const DARK = 0.5;        // seconds for the old picture and link to go
const REACH = 1.7;       // seconds for the new link to reach the desk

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

export function mountLoopScene(host: HTMLElement, labels: LoopLabels, picks: HTMLButtonElement[]): void {
  const colours: Palette = {
    night: css(host, 'var(--night)'), live: css(host, 'var(--live)'),
    lit: css(host, 'var(--seyd-on-scrim)'),
    sand: css(host, 'color-mix(in srgb, var(--seyd-amber) 45%, var(--seyd-on-scrim))'),
  };
  const { night, live, lit, sand } = colours;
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

  // ── sky, and the strip of sea and land, seen from above and cut open ──
  const time = { value: 0 }, shift = { value: 0 }, bed = { value: -7 };
  // Along the strip: the first place is all sea, the last has a pond.
  const strip = `uniform float t, ox, bed;
    float along(float x){ return mod(x - ox + ${ROUND / 2}., ${ROUND}.) - ${ROUND / 2}.; }
    float land(float u){ return smoothstep(20., 33., abs(u)); }
    float wave(vec2 p){ return .05*sin(p.x*1.1+t*.8)+.035*sin(p.x*2.3-t*1.1+p.y)+.03*sin(p.y*1.7+t*.6); }
    float pond(float u, float z){ float x = u + ${(ROUND - 3 * SPAN + 6.6).toFixed(1)}; return 1. - smoothstep(.8, 1.12, length(vec2(x / 6.6, z / 7.)) + .05 * sin(x * 1.7) + .04 * sin(z * 2.1)); }
    float water(float p){ return mix(0., ${(LAND - 0.07).toFixed(2)}, step(.02, p)); }
    float base(float u){
      float b = bed + .35*sin(u*.42) + .16*sin(u*1.3+1.) + .05*sin(u*4.1);
      float s = land(u);
      return mix(b, ${LAND.toFixed(1)}, s) + s * (1. - s) * .5 * sin(u * 2.1);
    }
    float ground(float u){ return base(u) - 1.15 * pond(u, 0.); }`;
  const project = 'gl_Position = projectionMatrix * viewMatrix * vec4(w, 1.);';
  const tone = '\n#include <colorspace_fragment>\n';
  const sky = add(scene, new THREE.PlaneGeometry(900, 200), new THREE.ShaderMaterial({
    uniforms: { a: { value: night }, b: { value: mix(night, live, 0.44) } },
    vertexShader: `varying float h; void main(){ vec4 w = modelMatrix * vec4(position, 1.); h = w.y; gl_Position = projectionMatrix * viewMatrix * w; }`,
    fragmentShader: `uniform vec3 a, b; varying float h; void main(){ gl_FragColor = vec4(mix(b, a, 1. - exp(-max(h, 0.) / 15.)), 1.);${tone}}`,
  }), 0, 90, -300);
  sky.renderOrder = -2;
  const surface = add(scene, new THREE.PlaneGeometry(500, 260, 700, 1).rotateX(-Math.PI / 2), new THREE.ShaderMaterial({
    uniforms: { t: time, ox: shift, bed, a: { value: mix(night, live, 0.13) }, b: { value: mix(night, live, 0.44) }, l: { value: mix(live, lit, 0.4) }, e: { value: mix(mix(night, live, 0.2), sand, 0.07) } },
    vertexShader: `${strip} varying vec3 w; void main(){ w = (modelMatrix * vec4(position, 1.)).xyz; w.y += max(0., base(along(w.x))); ${project} }`,
    fragmentShader: `${strip} uniform vec3 a, b, l, e; varying vec3 w; void main(){
      float u = along(w.x), z = -w.z - ${FAR}., d = clamp(z / 220., 0., 1.);
      float h = base(u + 1.2 * sin(z * .21) + .5 * sin(z * .6) * min(1., z)), p = pond(u, z);
      float wet = max(1. - smoothstep(-.05, .05, h), smoothstep(.05, .12, p));
      float g = wet * smoothstep(.055, .1, wave(vec2(u, w.z * 2.2))) * (1. - smoothstep(0., .22, d));
      float field = .5 + .5 * sin(u * .34361 + 2. * sin(z * .11)) * sin(z * .5 + sin(u * .19635));
      vec3 dry = mix(e, e * 1.35, field);
      vec3 c = mix(mix(dry, a, wet), b, sqrt(d));
      c = mix(c, l, .3 * max(1. - smoothstep(.0, .16, abs(h)), 1. - smoothstep(.0, .06, abs(p - .08))) * (1. - sqrt(d)));
      gl_FragColor = vec4(mix(c, l, g * .16), 1.);${tone}}`,
  }), 0, SEA, -FAR - 130);
  const section = add(scene, new THREE.PlaneGeometry(200, 18, 900, 1).translate(0, -9, 0), new THREE.ShaderMaterial({
    uniforms: { t: time, ox: shift, bed, a: { value: night }, b: { value: mix(night, live, 0.36) }, l: { value: mix(live, lit, 0.35) }, s: { value: mix(night, live, 0.17) }, e: { value: mix(mix(night, live, 0.18), sand, 0.12) } },
    vertexShader: `${strip} varying float y, wx, top, wet; void main(){
      vec3 w = (modelMatrix * vec4(position, 1.)).xyz; wx = w.x; float u = along(wx);
      float p = pond(u, 0.); top = ground(u);
      wet = water(p) + wave(vec2(u, w.z)) * (1. - .8 * step(.02, p));
      y = position.y;
      if (position.y > -.1) { y = max(top, wet); w.y += y; }
      ${project} }`,
    fragmentShader: `${strip} uniform vec3 a, b, l, s, e; varying float y, wx, top, wet; void main(){
      float u = along(wx), on = land(u), deep = top - y;
      vec3 earth = mix(s, mix(e, a, 1. - exp(-deep / 2.4)), on);
      earth += (l - earth) * .035 * on * smoothstep(.6, .95, sin(deep * 5. + .5 * sin(u * .7118) + .3 * sin(u * 2.3071))) * exp(-deep / 1.6);
      vec3 sea = mix(b, a, 1. - exp(-(wet - y) / 2.6));
      vec3 c = y < top ? earth : sea;
      float up = max(top, wet) - y;
      gl_FragColor = vec4(mix(c, l, .75 * (1. - smoothstep(.02, .07, up))), 1.);${tone}}`,
  }), 0, SEA, -FAR);

  // ── the places, each built when it is first needed ──
  const world = new THREE.Group();
  world.position.set(0, SEA, -FAR);
  scene.add(world);
  const built: (Place | undefined)[] = [];
  const place = (i: number): Place => {
    let p = built[i];
    if (!p) {
      p = built[i] = PLACES[i](colours);
      world.add(p.group);
      p.arrange?.(view());
      renderer.compile(p.feed.scene, p.feed.camera);
    }
    return p;
  };

  // ── the link: one line, light running both ways along it; radio is dashed ──
  const reach = { value: 1 }, shown = { value: 1 };
  type Line = THREE.Mesh<THREE.BufferGeometry, THREE.ShaderMaterial>;
  const line = (): Line => {
    const m = new THREE.Mesh(new THREE.BufferGeometry(), new THREE.ShaderMaterial({
      uniforms: { t: time, g: reach, f: shown, n: { value: 0 }, r: { value: new THREE.Vector2(0, 1) }, v: { value: live }, c: { value: lit } },
      vertexShader: 'varying float u, q; uniform vec2 r; void main(){ q = uv.x; u = mix(r.x, r.y, uv.x); gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.); }',
      fragmentShader: `uniform float t, g, f, n; uniform vec3 v, c; varying float u, q; void main(){
        if (u > g) discard;
        float out_ = exp(-9. * fract(t * .3 - u)), back = exp(-34. * fract(t * .3 + u + .45));
        float gap = n > 0. ? smoothstep(.28, .36, abs(fract(q * n - t * .7) - .5) + .12) : 1.;
        gap = n > 0. ? 1. - gap : 1.;
        gl_FragColor = vec4(mix(v, c, clamp(back * 1.4 + out_ * .25 + exp(-60. * (g - u)) * step(g, .999), 0., 1.)), (.62 + .38 * max(out_, back)) * f * gap);${tone}}`,
      transparent: true, depthWrite: false,
    }));
    m.frustumCulled = false;
    scene.add(m);
    return m;
  };
  const local = Array.from({ length: 6 }, line), hops = [line(), line(), line()];
  hops.forEach((m, i) => m.material.uniforms.r.value.set(...([[0.5, 0.68], [0.68, 0.84], [0.84, 1]] as const)[i]));
  let thick = 0.03;
  const draught = (m: Line, a: THREE.Vector3, b: THREE.Vector3, [bx, by] = [0, 0], n = 1, k = 1): void => {
    m.geometry.dispose();
    m.geometry = new THREE.TubeGeometry(new THREE.QuadraticBezierCurve3(a, a.clone().lerp(b, 0.5).add(new THREE.Vector3(bx, by, 0)), b), n, thick * k, 6);
  };
  /** From the robot to where the route enters the internet: pieces that end in the same place run side by side. */
  const wire = (all: Hop[], end: THREE.Vector3): void => {
    const steps: Hop[][] = [];
    let last = all[0].to;
    for (const h of all) {
      if (steps.length && h.to.distanceTo(last) < 0.05) { if (h.from.distanceTo(h.to) > 0.05) steps[steps.length - 1].push(h); } else steps.push([h]);
      last = h.to;
    }
    if (last.distanceTo(end) > 0.05) steps.push([{ from: last, to: end, radio: false }]);
    let k = 0;
    steps.forEach((side, i) => side.forEach((h) => {
      const m = local[k++], long = h.from.distanceTo(h.to);
      m.material.uniforms.r.value.set((i / steps.length) * 0.5, ((i + 1) / steps.length) * 0.5);
      m.material.uniforms.n.value = h.radio ? Math.max(3, Math.round(long / 0.36)) : 0;
      draught(m, h.from, h.to, h.bend, h.bend ? 32 : 1, h.radio ? 1.4 : 1);
    }));
    local.forEach((m, i) => { m.visible = i < k; });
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
  const target = new THREE.WebGLRenderTarget(1024, 576, { samples: 4 });
  const desk = new THREE.Group();
  scene.add(desk);
  const casing = new THREE.MeshStandardMaterial({ color: mix(night, lit, 0.2), roughness: 0.5 });
  const top = new THREE.MeshStandardMaterial({ color: mix(night, lit, 0.13), roughness: 0.7 });
  const monitor = new THREE.Group();
  monitor.rotation.y = -0.2;
  desk.add(monitor);
  add(monitor, new RoundedBoxGeometry(3.68, 2.13, 0.12, 4, 0.05), casing, 0, 0, -0.07);
  const picture = new THREE.MeshBasicMaterial({ map: target.texture, toneMapped: false });
  add(monitor, new THREE.PlaneGeometry(3.56, 2.0025), picture, 0, 0, 0.002);
  add(monitor, new RoundedBoxGeometry(0.34, 0.8, 0.1, 3, 0.03), casing, 0, -1.3, -0.16);
  add(monitor, new RoundedBoxGeometry(1.2, 0.05, 0.62, 3, 0.02), casing, 0, -1.62, -0.05);
  add(desk, new RoundedBoxGeometry(7.4, 0.1, 2.6, 3, 0.04), top, 1.5, -1.71, 0.55);
  add(desk, new THREE.BoxGeometry(7.2, 4, 2.4), new THREE.MeshStandardMaterial({ color: mix(night, lit, 0.05), roughness: 0.9 }), 1.5, -3.76, 0.55);
  const glow = new THREE.PointLight(live, 5, 5, 1.6);
  glow.position.set(-0.1, -0.7, 1);
  desk.add(glow);
  // The stick, which leans the way the robot is sent.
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

  // What the operator reads off the picture.
  const plate = document.createElement('canvas');
  plate.width = 1024; plate.height = 576;
  const ink = plate.getContext('2d')!;
  const face = getComputedStyle(host).getPropertyValue('--seyd-font-body') || 'sans-serif';
  const plateMap = new THREE.CanvasTexture(plate);
  plateMap.colorSpace = THREE.SRGBColorSpace;
  add(monitor, new THREE.PlaneGeometry(3.56, 2.0025), new THREE.MeshBasicMaterial({ map: plateMap, transparent: true, toneMapped: false }), 0, 0, 0.006);
  const annotate = (left: string, right: string): void => {
    ink.clearRect(0, 0, 1024, 576);
    ink.strokeStyle = ink.fillStyle = `#${lit.getHexString()}`;
    ink.lineWidth = 2;
    ink.globalAlpha = 0.6;
    ink.beginPath();
    for (const s of [-1, 1]) { ink.moveTo(512 + s * 16, 288); ink.lineTo(512 + s * 44, 288); }
    ink.stroke();
    ink.globalAlpha = 0.95;
    ink.font = `500 27px ${face}`;
    ink.shadowColor = `#${night.getHexString()}`;
    ink.shadowBlur = 9;
    ink.textAlign = 'left';
    ink.fillText(left, 36, 536);
    ink.textAlign = 'right';
    ink.fillText(right, 988, 536);
    ink.shadowBlur = 0;
    plateMap.needsUpdate = true;
  };
  const connecting = (): void => {
    ink.clearRect(0, 0, 1024, 576);
    ink.globalAlpha = 0.8;
    ink.fillStyle = `#${lit.getHexString()}`;
    ink.font = `500 27px ${face}`;
    ink.textAlign = 'center';
    ink.fillText('Connecting', 512, 296);
    plateMap.needsUpdate = true;
  };

  // ── layout: placed in page pixels, so the scene keeps clear of the text ──
  const peak = new THREE.Vector3(), inWeb = new THREE.Vector3(), gate = new THREE.Vector3(), last = new THREE.Vector3(), behind = new THREE.Vector3();
  let W = 1, H = 1, focus = 0, focusX = 0;
  const at = (px: number, py: number, d: number): THREE.Vector3 => {
    const unit = H / (2 * d * Math.tan((FOV / 2) * (Math.PI / 180)));
    return new THREE.Vector3((px - W / 2) / unit, (HORIZON * H - py) / unit, -d);
  };
  /** Whether the scene lies behind the text, rather than below it. */
  const beside = (): boolean => W > 1040;
  const view = (): View => ({
    beside: beside(), focus, width: W, height: H,
    local: (px, py, z) => { const v = at(px, py, FAR - z); return new THREE.Vector3(v.x - focusX, v.y - SEA, z); },
  });
  function layout(): void {
    W = host.clientWidth; H = host.clientHeight;
    renderer.setSize(W, H);
    eye.aspect = W / H;
    eye.setViewOffset(W, H, 0, (0.5 - HORIZON) * H, W, H);
    eye.updateProjectionMatrix();
    const left = Math.max(20, (W - 1200) / 2);
    const wide = beside() ? Math.min(590, W - left - 750) : Math.min(W * 0.6, 350);
    const cx = beside() ? left + 700 + wide / 2 : W - wide / 2 - Math.max(14, W * 0.035);
    focus = beside() ? left + 520 : W * 0.23;
    focusX = at(focus, 0, FAR).x;
    bed.value = at(0, H * 0.965, FAR).y - SEA;
    const cy = H * (beside() ? 0.44 : 0.5);
    desk.position.copy(at(cx, cy, NEAR));
    desk.scale.setScalar((at(cx + wide, cy, NEAR).x - desk.position.x) / 3.68);
    thick = at(W / 2 + (beside() ? 0.95 : 0.7), 0, FAR).x;
    for (const p of built) p?.arrange?.(view());
    // Point to point across the web; it ends behind the screen, which hides the join.
    const first = beside() ? left + 625 : W * 0.2, right = cx + wide / 2;
    gate.copy(at(first, H * (beside() ? 0.17 : 0.3), FAR));
    peak.copy(at(first + (right - first) * 0.33, H * (beside() ? 0.115 : 0.21), FAR));
    last.copy(at(cx + wide * (beside() ? 0.04 : 0.3), H * (beside() ? 0.165 : 0.24), FAR));
    behind.copy(at(cx + wide * (beside() ? 0.12 : 0.36), cy, FAR));
    spread(beside() ? first - 20 : 8, beside() ? Math.min(W, right + 60) : W - 8, H * 0.03, cy - wide * 0.3 - 26, [gate, peak, last]);
    inWeb.copy(at(cx + wide * 0.24, H * 0.05, FAR));
  }
  const put = (el: HTMLElement, { at: p, side, gap, down }: Mark): void => {
    const v = p.clone().project(eye), w = el.offsetWidth;
    const x = ((v.x + 1) / 2) * W + (side ? side * gap : 0) - (side === 1 ? 0 : side ? w : w / 2);
    el.style.transform = `translate(${Math.max(12, Math.min(x, W - w - 12))}px, ${((1 - v.y) / 2) * H + down - el.offsetHeight / 2}px)`;
  };

  // ── the journey ──
  let here = 0, onScreen = 0, cam = 0, from = 0, to = 0, moved = 1, ride = 1; // `moved` runs from 0 to 1 on the way
  let since = 0, away = 9, auto = true;                                       // seconds at this place, and since it was left
  let clock = 0, nextShot = 0, nextPlate = 0, bright = 1;
  const now = new THREE.Vector2();
  const still = matchMedia('(prefers-reduced-motion: reduce)');
  const ease = (k: number): number => k * k * k * (k * (k * 6 - 15) + 10);

  function say(): void {
    const p = place(here);
    labels.station.textContent = p.station;
    labels.machine.textContent = p.machine;
    labels.uplink.textContent = p.uplink;
    picks.forEach((b, i) => b.setAttribute('aria-pressed', String(i === here)));
  }
  function show(i: number): void {
    onScreen = i;
    now.set(...place(i).views[0]);
    nextShot = nextPlate = 0;
  }
  function go(i: number): void {
    if (i === here) return;
    place(i);
    from = cam;
    to = i * SPAN;
    to += ROUND * Math.round((cam - to) / ROUND);
    if (auto && to < cam) to += ROUND; // onwards, rather than back
    here = i; moved = 0; since = 0; away = 0;
    ride = 3 + 0.8 * (Math.abs(to - from) / SPAN);
    host.classList.add('moving');
    picks.forEach((b, k) => b.setAttribute('aria-pressed', String(k === here)));
    if (still.matches) { cam = to; moved = 1; arrive(); show(i); reach.value = shown.value = bright = 1; step(0); draw(); }
  }
  function arrive(): void {
    cam = to = here * SPAN;
    reach.value = 0;
    say();
    host.classList.remove('moving');
  }

  function step(dt: number): void {
    clock += dt;
    time.value = clock;
    away += dt;
    if (moved < 1) {
      shown.value = Math.max(0, 1 - away / DARK);
      bright = Math.min(bright, shown.value);
      if (bright === 0 && onScreen !== here) { show(here); connecting(); nextPlate = Infinity; }
      moved = Math.min(1, moved + dt / ride);
      cam = from + (to - from) * ease(moved);
      if (moved === 1) arrive();
    } else {
      since += dt;
      shown.value = 1;
      reach.value = Math.min(1, reach.value + dt / REACH);
      if (reach.value === 1) { bright = Math.min(1, bright + dt * 2.5); if (nextPlate === Infinity) nextPlate = 0; }
      if (auto && since > STAY) go((here + 1) % PLACES.length);
    }
    // Lower over the sea, higher over land.
    const off = Math.abs(cam - ROUND * Math.round(cam / ROUND));
    const y = SEA - LIFT * THREE.MathUtils.smoothstep(off, 8, 48);
    world.position.set(focusX - cam, y, -FAR);
    shift.value = world.position.x;
    surface.position.y = section.position.y = y;
    built.forEach((p, i) => {
      if (!p) return;
      const x = i * SPAN + ROUND * Math.round((cam - i * SPAN) / ROUND);
      p.group.position.set(x, i ? LAND * (1 - p.group.scale.y) : 0, 0);
      p.group.visible = Math.abs(x - cam) < SPAN * 1.2;
    });

    const p = place(onScreen);
    const view = p.views[Math.floor(since / LEG + (moved < 1 ? 0 : 1)) % p.views.length];
    const push = new THREE.Vector2(...view).sub(now);
    if (moved < 1 || reach.value < 1) push.set(0, 0);
    const lean = Math.min(1, dt * 4);
    stick.rotation.z += (-push.x * 0.34 - stick.rotation.z) * lean;
    stick.rotation.x += (-push.y * 0.26 - stick.rotation.x) * lean;
    // The robot answers the stick, so it starts after it and eases in and out.
    now.x -= stick.rotation.z * dt * 2;
    now.y -= stick.rotation.x * dt * 2.6;
    built.forEach((q, i) => {
      if (q?.group.visible) q.step(clock, i === onScreen ? now.x : q.views[0][0], i === onScreen ? now.y : q.views[0][1], i === onScreen ? push.x : 0);
    });
    scene.updateMatrixWorld(true);
    const linked = place(moved < 1 && shown.value > 0 && onScreen !== here ? onScreen : here);
    const lit_ = shown.value > 0;
    if (lit_) {
      const enter = linked.entry?.() ?? gate;
      wire(linked.hops(), enter);
      [enter, peak, last, behind].forEach((a, i, all) => { if (i < 3) draught(hops[i], a, all[i + 1]); });
      refill(onRoute, [enter, peak, last]);
    }
    for (const m of hops) m.visible = lit_;
    if (!lit_) for (const m of local) m.visible = false;
    (onRoute.material as THREE.PointsMaterial).opacity = shown.value;
    p.feed.step(clock, now.x, now.y);
  }

  function draw(): void {
    if (clock >= nextShot && bright > 0) { // the robot's camera, at a camera's pace
      nextShot = clock + 1 / 30;
      const { feed } = place(onScreen);
      renderer.setRenderTarget(target);
      renderer.render(feed.scene, feed.camera);
      renderer.setRenderTarget(null);
    }
    picture.color.setScalar(bright);
    if (clock >= nextPlate) { nextPlate = clock + 0.2; annotate(...place(onScreen).read(now.x, now.y, clock)); }
    renderer.render(scene, eye);
    put(labels.operator, mark(monitor.localToWorld(new THREE.Vector3(beside() ? -1.2 : -0.9, 1.07, 0)), 1, 0, -16));
    put(labels.network, mark(inWeb, 1, 0));
    put(labels.link, mark(peak, 0, 0, -21));
    const { station, machine, uplink } = place(here).marks();
    put(labels.station, station);
    put(labels.machine, machine);
    put(labels.uplink, uplink);
  }

  layout();
  clock = 4; // start with light on the line
  show(0);
  say();
  step(0);
  draw();
  host.classList.add('ready');
  picks.forEach((b, i) => b.addEventListener('click', () => { auto = false; go(i); }));

  let visible = true, before = 0, raf = 0;
  const tick = (t: number): void => {
    raf = 0;
    step(Math.min(0.05, (t - before) / 1000 || 0));
    before = t;
    draw();
    run();
  };
  const run = (): void => { if (!raf && visible && !document.hidden && !still.matches) raf = requestAnimationFrame(tick); };
  const wake = (): void => { before = performance.now(); run(); };
  new ResizeObserver(() => { layout(); step(0); draw(); }).observe(host);
  new IntersectionObserver(([e]) => { visible = e.isIntersecting; if (visible) wake(); }).observe(host);
  document.addEventListener('visibilitychange', wake);
  still.addEventListener('change', wake);
  // The other places, one at a time while nothing else is going on.
  const ahead = (i: number): void => { if (i < PLACES.length) setTimeout(() => { place(i); step(0); ahead(i + 1); }, 1500); };
  ahead(1);
}
