// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// What the hero's places are built with: the palette and a few shapes, and what
// each place tells the scene about itself.
import * as THREE from 'three';

export interface Palette { night: THREE.Color; live: THREE.Color; lit: THREE.Color; sand: THREE.Color }

/** What the robot's camera sees: drawn on the operator's screen. */
export interface Feed {
  scene: THREE.Scene; camera: THREE.PerspectiveCamera;
  /** `x` and `y`, about -1 to 1: where the operator has steered. */
  step(t: number, x: number, y: number): void;
}

/** One piece of the way from the robot to the internet, in world coordinates. */
export interface Hop { from: THREE.Vector3; to: THREE.Vector3; bend?: [number, number]; radio: boolean }

export interface View {
  beside: boolean;
  /** A place on the page (pixels) as local coordinates of the place, at depth `z`. */
  local(px: number, py: number, z: number): THREE.Vector3;
  focus: number; width: number; height: number;
}

/** Where a label goes: beside a point (`side` -1 left, 1 right, `gap` pixels off) or centred on it (0), and `down` pixels below. */
export interface Mark { at: THREE.Vector3; side: -1 | 0 | 1; gap: number; down: number }
export const mark = (at: THREE.Vector3, side: -1 | 0 | 1, gap: number, down = 0): Mark => ({ at, side, gap, down });

/** Somewhere a robot works. Its origin is at sea level, in the plane where the ground is cut open. */
export interface Place {
  group: THREE.Group;
  feed: Feed;
  station: string; machine: string; uplink: string;
  /** Where the operator sends the robot, one after the other. */
  views: [number, number][];
  /** Two readings, for the lower corners of the screen. */
  read(x: number, y: number, t: number): [string, string];
  arrange?(v: View): void;
  step(t: number, x: number, y: number, pushX: number): void;
  /** From the robot to the last antenna or cable end; the scene goes on from there. */
  hops(): Hop[];
  marks(): { station: Mark; machine: Mark; uplink: Mark };
  /** Where the route enters the internet, if not at the lit point the scene has for it. */
  entry?(): THREE.Vector3;
}

/** How far the land lies above the sea. */
export const LAND = 0.5;

/** Mixed as the eye sees it (sRGB), so 0.1 is a dark tone rather than a mid grey. */
export function mix(a: THREE.Color, b: THREE.Color, k: number): THREE.Color {
  const A = a.clone().convertLinearToSRGB(), B = b.clone().convertLinearToSRGB();
  return A.lerp(B, k).convertSRGBToLinear();
}

export function add(to: THREE.Object3D, g: THREE.BufferGeometry, m: THREE.Material, x = 0, y = 0, z = 0): THREE.Mesh {
  const mesh = new THREE.Mesh(g, m);
  mesh.position.set(x, y, z);
  to.add(mesh);
  return mesh;
}

export function randomiser(seed: number): () => number {
  return () => (seed = (seed * 16807) % 2147483647) / 2147483647;
}

export const paint = (color: THREE.Color, roughness = 0.6, metalness = 0): THREE.MeshStandardMaterial =>
  new THREE.MeshStandardMaterial({ color, roughness, metalness });
export const flat = (color: THREE.Color): THREE.MeshBasicMaterial => new THREE.MeshBasicMaterial({ color });

/** A canvas to draw on, as a texture. */
export function drawn(w: number, h: number, draw: (c: CanvasRenderingContext2D) => void): THREE.CanvasTexture {
  const canvas = document.createElement('canvas');
  canvas.width = w; canvas.height = h;
  draw(canvas.getContext('2d')!);
  const t = new THREE.CanvasTexture(canvas);
  t.colorSpace = THREE.SRGBColorSpace;
  return t;
}

/** The evening sky behind a camera on land. */
export function dusk({ night, live, lit }: Palette): THREE.CanvasTexture {
  return drawn(4, 256, (c) => {
    const g = c.createLinearGradient(0, 0, 0, 256);
    g.addColorStop(0, `#${mix(night, live, 0.22).getHexString()}`);
    g.addColorStop(0.62, `#${mix(mix(night, live, 0.62), lit, 0.12).getHexString()}`);
    g.addColorStop(1, `#${mix(night, live, 0.5).getHexString()}`);
    c.fillStyle = g;
    c.fillRect(0, 0, 4, 256);
  });
}

/** A line of hills against the sky, which runs out at both ends. */
export function hills(seed: number, wide: number, tall: number, m: THREE.Material): THREE.Mesh {
  const s = new THREE.Shape();
  s.moveTo(-wide / 2, -1);
  for (let i = 0; i <= 90; i++) {
    const u = i / 90, x = (u - 0.5) * wide;
    const h = 0.55 + 0.25 * Math.sin(x * 0.17 + seed) + 0.14 * Math.sin(x * 0.41 + seed * 2.3) + 0.05 * Math.sin(x * 1.1 + seed);
    s.lineTo(x, tall * h * Math.sin(u * Math.PI) ** 0.7);
  }
  s.lineTo(wide / 2, -1);
  return new THREE.Mesh(new THREE.ShapeGeometry(s), m);
}

/** A bar from one point to another. */
export function bar(to: THREE.Object3D, a: THREE.Vector3, b: THREE.Vector3, r: number, m: THREE.Material): THREE.Mesh {
  const mesh = add(to, new THREE.CylinderGeometry(r, r, a.distanceTo(b), 8), m);
  mesh.position.copy(a).lerp(b, 0.5);
  mesh.quaternion.setFromUnitVectors(new THREE.Vector3(0, 1, 0), b.clone().sub(a).normalize());
  return mesh;
}

export const spot = (o: THREE.Object3D, x = 0, y = 0, z = 0): THREE.Vector3 => o.localToWorld(new THREE.Vector3(x, y, z));
