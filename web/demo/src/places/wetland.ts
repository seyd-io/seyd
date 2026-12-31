// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// A bird station in a wetland, with nobody in it: cameras on posts, which the
// operator turns and zooms. No cable and no coverage, so a radio link over the
// hills to where there is one.
import * as THREE from 'three';
import { RoundedBoxGeometry } from 'three/addons/geometries/RoundedBoxGeometry.js';
import { add, bar, drawn, dusk, flat, hills, LAND, mark, mix, paint, randomiser, spot, type Feed, type Palette, type Place } from './kit';

interface Crane { bird: THREE.Group; neck: THREE.Group }

/** A crane, about 1.2 high, facing +x. */
function crane({ night, live, lit, sand }: Palette): Crane {
  const bird = new THREE.Group();
  const grey = paint(mix(night, lit, 0.88), 0.8), dark = paint(mix(night, lit, 0.2), 0.8), bill = paint(mix(night, sand, 0.85), 0.6);
  const body = add(bird, new THREE.SphereGeometry(0.2, 28, 18), grey, 0, 0.72, 0);
  body.scale.set(1.45, 0.9, 0.8);
  body.rotation.z = 0.25;
  for (let i = 0; i < 6; i++) { // the drooping tail
    const f = add(bird, new THREE.SphereGeometry(0.1, 12, 8), i % 2 ? dark : paint(mix(night, lit, 0.62), 0.8), -0.27 - i * 0.02, 0.62 - i * 0.022, (i - 2.5) * 0.034);
    f.scale.set(1.5, 0.42, 0.34);
    f.rotation.z = 0.9;
  }
  for (const [x, z] of [[0.03, 0.06], [-0.04, -0.06]]) {
    bar(bird, new THREE.Vector3(x, 0, z), new THREE.Vector3(x - 0.03, 0.32, z), 0.011, dark);
    bar(bird, new THREE.Vector3(x - 0.03, 0.32, z), new THREE.Vector3(x, 0.62, z), 0.014, dark);
  }
  const neck = new THREE.Group();
  neck.position.set(0.2, 0.78, 0);
  const s = new THREE.CatmullRomCurve3([[0, 0, 0], [0.13, 0.1, 0], [0.1, 0.27, 0], [0.13, 0.42, 0]].map(([x, y, z]) => new THREE.Vector3(x, y, z)));
  add(neck, new THREE.TubeGeometry(s, 24, 0.036, 12), dark);
  add(neck, new THREE.SphereGeometry(0.07, 14, 10), grey, 0.02, 0.02, 0).scale.set(1.3, 1, 1);
  const head = new THREE.Group();
  head.position.set(0.14, 0.45, 0);
  add(head, new THREE.SphereGeometry(0.052, 16, 12), dark).scale.set(1.3, 1, 0.9);
  add(head, new THREE.SphereGeometry(0.03, 12, 8), flat(mix(sand, live, 0.15)), 0.005, 0.034, 0).scale.set(1.3, 0.6, 1);
  add(head, new THREE.ConeGeometry(0.018, 0.17, 10).rotateZ(-Math.PI / 2), bill, 0.13, -0.008, 0);
  add(head, new THREE.SphereGeometry(0.009, 8, 6), flat(lit), 0.03, 0.012, 0.043);
  neck.add(head);
  bird.add(neck);
  return { bird, neck };
}
/** Now and then it bends down to feed. */
function feedOn(c: Crane, t: number): void {
  const down = THREE.MathUtils.smoothstep(Math.sin(t * 0.32), 0.45, 0.9);
  c.neck.rotation.z = -down * 2.15 + Math.sin(t * 0.9) * 0.05;
}

function reeds(colours: Palette, n: number, tall: number, where: (r: () => number) => [number, number], seed: number, k: number): THREE.InstancedMesh {
  const rnd = randomiser(seed), at = new THREE.Object3D(), c = new THREE.Color();
  const m = new THREE.InstancedMesh(new THREE.ConeGeometry(tall * 0.013, tall, 5).translate(0, tall / 2, 0), new THREE.MeshStandardMaterial({ roughness: 0.9 }), n);
  for (let i = 0; i < n; i++) {
    const [x, z] = where(rnd);
    at.position.set(x, 0, z);
    at.rotation.set((rnd() - 0.5) * 0.3, rnd() * 3, (rnd() - 0.5) * 0.36);
    at.scale.set(1, 0.6 + rnd() * 0.6, 1);
    at.updateMatrix();
    m.setMatrixAt(i, at.matrix);
    m.setColorAt(i, c.copy(mix(colours.night, rnd() < 0.3 ? colours.sand : colours.live, k * (0.7 + rnd() * 0.5))));
  }
  return m;
}

/** The camera's picture, far zoomed in. */
function telephoto(colours: Palette): Feed {
  const { night, live, lit, sand } = colours;
  const scene = new THREE.Scene(), camera = new THREE.PerspectiveCamera(13, 16 / 9, 0.5, 200);
  scene.background = dusk(colours);
  scene.fog = new THREE.Fog(mix(mix(night, live, 0.55), lit, 0.1), 13, 46);
  scene.add(new THREE.HemisphereLight(mix(live, lit, 0.75), mix(night, live, 0.4), 1.6));
  const sun = new THREE.DirectionalLight(mix(sand, lit, 0.3), 2.8);
  sun.position.set(-6, 5, 7);
  scene.add(sun);
  const time = { value: 0 };
  add(scene, new THREE.PlaneGeometry(80, 80).rotateX(-Math.PI / 2), new THREE.ShaderMaterial({
    uniforms: { t: time, a: { value: mix(night, live, 0.36) }, b: { value: mix(mix(night, live, 0.6), lit, 0.12) }, l: { value: mix(live, lit, 0.55) } },
    vertexShader: 'varying vec3 w; void main(){ w = (modelMatrix * vec4(position, 1.)).xyz; gl_Position = projectionMatrix * viewMatrix * vec4(w, 1.); }',
    fragmentShader: `uniform float t; uniform vec3 a, b, l; varying vec3 w; void main(){
      float r = sin(w.z * 16. + sin(w.x * 1.7 + t * .5) * 1.4 + t * 1.3) * sin(w.z * 5.3 - t * .6 + w.x * .8);
      vec3 c = mix(a, b, smoothstep(5., -22., w.z));
      gl_FragColor = vec4(mix(c, l, smoothstep(.55, 1., r) * .3), .84);
      #include <colorspace_fragment>
    }`, transparent: true,
  }));
  // Each bird, and the same bird upside down under the water's surface.
  const flock = [[-1.15, 0, 0, 1], [0.72, -0.5, Math.PI, 0.96], [2.05, -2.4, 0.3, 0.92], [-3.1, -4, 2.8, 0.9]].map(([x, z, turn, k], i) => {
    const pair = [1, -1].map((up) => {
      const c = crane(colours);
      c.bird.position.set(x, -0.06 * up, z);
      c.bird.rotation.y = turn;
      c.bird.scale.set(k, k * up, k);
      scene.add(c.bird);
      return c;
    });
    return { pair, at: i * 5.1 };
  });
  const bank = (z0: number, deep: number, wide: number) => (r: () => number): [number, number] => [(r() - 0.5) * wide, z0 - r() * deep];
  const back = reeds(colours, 1500, 1.7, bank(-7, 6, 22), 21, 0.75);
  const far = reeds(colours, 900, 2.6, bank(-17, 6, 34), 5, 0.6);
  const tuft = reeds(colours, 70, 0.75, (r) => { const s = r() < 0.5 ? -2.1 : 1.45; return [s + (r() + r() - 1) * 0.35, 0.6 + (r() - 0.5) * 0.4]; }, 8, 0.72);
  const close = reeds(colours, 60, 1.2, (r) => [(r() < 0.5 ? -1 : 1) * (1.7 + r() * 1.7), 3.5 + r()], 13, 0.42);
  scene.add(back, far, tuft, close);
  return {
    scene, camera,
    step(t, x, y) {
      time.value = t;
      const zoom = 13 - y * 2.6;
      if (Math.abs(camera.fov - zoom) > 0.01) { camera.fov = zoom; camera.updateProjectionMatrix(); }
      camera.position.set(0, 1.9, 12.5);
      camera.lookAt(x * 1.25 + Math.sin(t * 0.7) * 0.006, 0.62 + Math.sin(t * 0.9) * 0.004, 0);
      for (const { pair, at } of flock) for (const c of pair) feedOn(c, t + at);
      tuft.rotation.z = Math.sin(t * 0.8) * 0.012;
      close.rotation.z = Math.sin(t * 0.7 + 1) * 0.016;
    },
  };
}

export function wetland(colours: Palette): Place {
  const { night, live, lit } = colours;
  const group = new THREE.Group(), y = LAND;
  const wood = paint(mix(night, colours.sand, 0.5), 0.85), plank = paint(mix(night, colours.sand, 0.36), 0.9);
  const white = paint(mix(night, lit, 0.9), 0.5), dark = paint(mix(night, lit, 0.26), 0.6);
  // The hide, on stilts at the edge of the water.
  const hide = new THREE.Group();
  hide.position.set(1.1, y, -2.2);
  hide.rotation.y = -0.32;
  for (const x of [-0.85, 0.85]) for (const z of [-0.55, 0.55]) add(hide, new THREE.CylinderGeometry(0.06, 0.06, 1.5, 8), plank, x, 0.6, z);
  add(hide, new THREE.BoxGeometry(2.3, 0.1, 1.6), plank, 0, 1.3, 0);
  add(hide, new THREE.BoxGeometry(1.95, 1.15, 1.25), wood, 0, 1.92, 0);
  for (let i = 1; i < 6; i++) add(hide, new THREE.BoxGeometry(1.97, 0.02, 1.27), plank, 0, 1.36 + i * 0.19, 0);
  add(hide, new THREE.BoxGeometry(1.5, 0.22, 1.28), paint(mix(night, live, 0.12), 0.4), 0, 2.08, 0);
  const roof = add(hide, new THREE.BoxGeometry(2.35, 0.08, 1.75), dark, 0, 2.62, 0);
  roof.rotation.x = 0.2;
  const cells = drawn(256, 128, (c) => {
    c.fillStyle = `#${mix(night, live, 0.4).getHexString()}`;
    c.fillRect(0, 0, 256, 128);
    c.strokeStyle = `#${mix(live, lit, 0.4).getHexString()}`;
    c.lineWidth = 3;
    for (let i = 0; i <= 8; i++) { c.moveTo(i * 32, 0); c.lineTo(i * 32, 128); }
    for (let i = 0; i <= 4; i++) { c.moveTo(0, i * 32); c.lineTo(256, i * 32); }
    c.stroke();
  });
  const solar = add(hide, new THREE.PlaneGeometry(1.7, 0.95).rotateX(-Math.PI / 2), new THREE.MeshStandardMaterial({ map: cells, roughness: 0.3 }), -0.1, 2.7, 0.12);
  solar.rotation.x = 0.2;
  add(hide, new THREE.CylinderGeometry(0.035, 0.045, 2.6, 8), dark, 0.95, 3.4, -0.4);
  const dish = new THREE.Group();
  dish.position.set(0.95, 4.5, -0.4);
  dish.rotation.y = 0.9;
  add(dish, new THREE.SphereGeometry(0.36, 24, 10, 0, Math.PI * 2, 0, 0.95).rotateX(-Math.PI / 2).translate(0, 0, 0.3), new THREE.MeshStandardMaterial({ color: mix(night, lit, 0.9), roughness: 0.5, side: THREE.DoubleSide }));
  hide.add(dish);
  group.add(hide);

  // Cameras on posts, two in the water and one on the hide's rail.
  const camera = (x: number, z: number, post: number, k: number): THREE.Group => {
    const at = new THREE.Group();
    at.position.set(x, y, z);
    add(at, new THREE.CylinderGeometry(0.045 * k, 0.055 * k, post + 0.9, 8), dark, 0, (post - 0.9) / 2, 0);
    const head = new THREE.Group();
    head.position.y = post;
    head.scale.setScalar(k);
    add(head, new THREE.CylinderGeometry(0.13, 0.15, 0.12, 18), white, 0, 0.06, 0);
    add(head, new RoundedBoxGeometry(0.62, 0.28, 0.3, 3, 0.08), white, -0.06, 0.3, 0);
    add(head, new RoundedBoxGeometry(0.74, 0.04, 0.36, 2, 0.02), white, -0.1, 0.47, 0);
    add(head, new THREE.CylinderGeometry(0.115, 0.115, 0.1, 18).rotateZ(Math.PI / 2), dark, -0.4, 0.3, 0);
    add(head, new THREE.SphereGeometry(0.055, 12, 8), flat(mix(live, lit, 0.5)), -0.43, 0.3, 0);
    at.add(head);
    group.add(at);
    return head;
  };
  const main = camera(-1.7, -0.5, 1.75, 1), other = camera(-6.6, -1.8, 1.4, 0.8);

  const birds = [[-4.1, -0.7, Math.PI, 1], [-3.1, -1.5, 0.2, 0.92], [-8.7, -0.9, 0.4, 0.95], [-5.4, -3.4, 2.7, 0.9], [-10.8, -2.5, 3, 0.9]].map(([x, z, turn, k], i) => {
    const c = crane(colours);
    c.bird.position.set(x, y - 0.12, z);
    c.bird.rotation.y = turn;
    c.bird.scale.setScalar(k);
    group.add(c.bird);
    return { c, at: i * 4.3 };
  });
  const stand = (n: number, x: number, wide: number, z: number, deep: number, tall: number, seed: number): void => {
    const r = reeds(colours, n, tall, (rnd) => [x + (rnd() + rnd() - 1) * wide, z - rnd() * deep], seed, 0.62);
    r.position.y = y - 0.1;
    group.add(r);
  };
  stand(90, -1.1, 0.6, -0.2, 0.9, 1.05, 4);
  stand(110, -12.6, 1.8, 0, 2, 1.1, 6);
  stand(420, -6.5, 9, -7.4, 2.5, 1, 9);
  stand(60, -6, 0.6, -0.9, 0.7, 0.7, 12);
  for (const [seed, wide, tall, z, k, x] of [[1, 90, 4.6, -84, 0.27, -4], [4.4, 34, 3.4, -44, 0.19, 9]]) {
    const h = hills(seed, wide, tall, flat(mix(night, live, k)));
    h.position.set(x, y, z);
    group.add(h);
  }
  // The other end of the radio link, on the hill.
  const relay = new THREE.Group(), steel = paint(mix(night, lit, 0.72), 0.6);
  relay.position.set(6.3, y + 2.1, -30);
  for (const x of [-0.42, 0.42]) bar(relay, new THREE.Vector3(x, 0, 0), new THREE.Vector3(x * 0.2, 5, 0), 0.055, steel);
  for (let i = 0; i < 6; i++) {
    const a = 0.42 * (1 - i * 0.133), b = 0.42 * (1 - (i + 1) * 0.133), s = i % 2 ? 1 : -1;
    bar(relay, new THREE.Vector3(-a * s, i * 0.83, 0), new THREE.Vector3(b * s, (i + 1) * 0.83, 0), 0.03, steel);
  }
  add(relay, new THREE.SphereGeometry(0.46, 20, 12), white, -0.2, 4.3, 0.2).scale.z = 0.4;
  add(relay, new THREE.SphereGeometry(0.11, 10, 8), flat(live), 0, 5.1, 0);
  group.add(relay);
  // A skein on its way in.
  const wing = new THREE.BufferGeometry().setAttribute('position', new THREE.Float32BufferAttribute([0, 0, -0.09, 0.62, 0.05, 0.04, 0, 0, 0.09], 3));
  const feather = new THREE.MeshBasicMaterial({ color: mix(night, lit, 0.62), side: THREE.DoubleSide });
  const skein = new THREE.Group();
  for (let i = 0; i < 9; i++) {
    const b = new THREE.Group(), side = i % 2 ? 1 : -1, n = Math.ceil(i / 2);
    b.position.set(n * 1, side * n * 0.16, side * n * 0.9);
    for (const s of [1, -1]) { const w = add(b, wing, feather); w.rotation.y = s > 0 ? -Math.PI / 2 : Math.PI / 2; }
    add(b, new THREE.SphereGeometry(0.07, 8, 6), feather).scale.set(4, 0.8, 0.8);
    skein.add(b);
  }
  skein.scale.setScalar(0.7);
  group.add(skein);
  return {
    group, feed: telephoto(colours), station: 'Bird station', machine: 'Steerable camera', uplink: 'Long-range radio',
    views: [[-0.9, 0.45], [0.05, -0.7], [0.6, 0.5], [-0.35, -0.3], [-0.95, 0.9]],
    read: (x, z) => [`Zoom ${(12 + z * 3).toFixed(1)}×`, `Pan ${String(Math.round(318 + x * 14))}°`],
    arrange(v) { group.scale.setScalar(v.beside ? 1 : 0.84); },
    step(t, x, z) {
      main.rotation.set(0, 0.35 - x * 0.75, -0.05 + z * 0.1);
      other.rotation.y = Math.sin(t * 0.25) * 0.9;
      birds.forEach(({ c, at }) => feedOn(c, t + at));
      const fly = (t * 0.55) % 60;
      skein.position.set(16 - fly, y + 3.6 + Math.sin(t * 0.2) * 0.2, -22);
      skein.children.forEach((b, i) => { const f = Math.sin(t * 5 - i * 0.7) * 0.5; b.children[0].rotation.x = f; b.children[1].rotation.x = -f; });
    },
    hops: () => [
      { from: spot(main, 0, 0, 0), to: spot(hide, -0.9, 1.4, 0.7), bend: [0, -0.5], radio: false },
      { from: spot(hide, 0.95, 4.5, -0.3), to: spot(relay, -0.2, 4.3, 0.2), bend: [0, 0.3], radio: true },
      { from: spot(relay, 0, 5.1, 0), to: spot(relay, 0, 5.11, 0), radio: false },
    ],
    marks: () => ({
      station: mark(spot(hide, 0, 0, 1), 0, 0, 20),
      machine: mark(spot(main, 0, 0.5, 0), 0, 0, -16),
      uplink: mark(spot(dish), -1, 16),
    }),
  };
}
