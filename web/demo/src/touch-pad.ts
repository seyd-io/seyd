// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// On-screen buttons for a finger: two crosses over the lower corners of the
// picture, each button standing in for the key named in its `data-key`. A
// button counts as held for as long as the finger is on it, and several can be
// held at once (forward with the left thumb, turning with the right). Shown on
// devices with a touch screen only (pilot/index.html).

/** What can be held or pressed with a key: the camera's and the drone's controllers. */
export interface KeyTarget { hold(code: string, on: boolean): void }

type Key = [code: string, label: string, glyph: string, place: 'up' | 'left' | 'right' | 'down' | 'mid'];

const MOVE: Key[] = [
  ['ArrowUp', 'Forward', '▲', 'up'], ['ArrowLeft', 'Left', '◀', 'left'],
  ['ArrowRight', 'Right', '▶', 'right'], ['ArrowDown', 'Back', '▼', 'down'],
];
const FLIGHT: Key[] = [
  ['KeyR', 'Climb', 'up', 'up'], ['KeyQ', 'Turn left', '↺', 'left'],
  ['KeyE', 'Turn right', '↻', 'right'], ['KeyF', 'Descend', 'down', 'down'],
];
const LOOK: Key[] = [
  ['ArrowUp', 'Look up', '▲', 'up'], ['ArrowLeft', 'Look left', '◀', 'left'],
  ['ArrowRight', 'Look right', '▶', 'right'], ['ArrowDown', 'Look down', '▼', 'down'],
];
const ZOOM: Key[] = [
  ['Equal', 'Zoom in', '+', 'up'], ['KeyH', 'Home position', 'home', 'mid'], ['Minus', 'Zoom out', '−', 'down'],
];

/** Fill `root` with the buttons for one kind of robot, or empty it. */
export function mountTouchPad(root: HTMLElement, kind: 'flight' | 'ptz' | null, target: KeyTarget | null): void {
  root.replaceChildren();
  root.hidden = !kind || !target;
  if (!kind || !target) return;
  for (const keys of kind === 'flight' ? [MOVE, FLIGHT] : [LOOK, ZOOM]) {
    const cross = document.createElement('div');
    cross.className = 'cross';
    for (const [code, label, glyph, place] of keys) cross.append(button(code, label, glyph, place, target));
    root.append(cross);
  }
}

function button(code: string, label: string, glyph: string, place: string, target: KeyTarget): HTMLButtonElement {
  const b = document.createElement('button');
  b.type = 'button';
  b.className = `key ${place}`;
  b.dataset.key = code;
  b.textContent = glyph;
  b.setAttribute('aria-label', label);
  const release = () => { if (!b.classList.contains('held')) return; b.classList.remove('held'); target.hold(code, false); };
  b.addEventListener('pointerdown', (e) => {
    e.preventDefault();
    // Without the capture a finger that slides off would leave the key held.
    try { b.setPointerCapture(e.pointerId); } catch { /* the pointer is already gone */ }
    b.classList.add('held');
    target.hold(code, true);
  });
  for (const t of ['pointerup', 'pointercancel', 'lostpointercapture']) b.addEventListener(t, release);
  b.addEventListener('contextmenu', (e) => e.preventDefault());   // a long press is a hold here
  return b;
}
