// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// Two lanes carrying the same video over the same bad link. The reliable
// tunnel delivers in order, so one lost piece holds back every frame behind
// it. Seyd rebuilds the piece from spare data sent with the frame. An
// illustration of the two behaviours, not a measurement.

const PIECES = 5;
const EVERY = 0.62;    // seconds between frames
const TRANSIT = 3.4;   // seconds across the lane
const RESEND = 2.1;    // extra wait while the tunnel asks again
const LOSSES = new Map([[3, 2], [11, 3]]); // frame → lost piece
const LOOP = 16;
const LOST_AT = 0.52;  // where on the way the piece disappears

export interface Lane { canvas: HTMLCanvasElement; state: HTMLElement }

export function mountVideoLanes(tunnel: Lane, ours: Lane): void {
  const canvas = tunnel.canvas;
  const pens = [tunnel.canvas.getContext('2d')!, ours.canvas.getContext('2d')!];
  let g = pens[0];
  let w = 0, h = 0, ink = '', live = '', warn = '', faint = '';
  const read = (): void => {
    const s = getComputedStyle(canvas);
    const v = (n: string): string => s.getPropertyValue(n).trim();
    ink = v('--seyd-on-scrim-2'); live = v('--seyd-accent'); warn = v('--seyd-amber'); faint = v('--seyd-on-scrim');
    const dpr = Math.min(devicePixelRatio, 2);
    w = canvas.clientWidth; h = canvas.clientHeight;
    for (const p of pens) {
      p.canvas.width = w * dpr; p.canvas.height = h * dpr;
      p.setTransform(dpr, 0, 0, dpr, 0, 0);
    }
  };
  const lost = (n: number): number | undefined => LOSSES.get(((n % LOOP) + LOOP) % LOOP);
  const arrives = (n: number): number => n * EVERY + TRANSIT;
  /** When the tunnel can hand frame n over: not before every earlier one. */
  const released = (n: number): number => {
    let t = arrives(n);
    for (let k = n; k > n - LOOP; k--) if (lost(k) !== undefined) t = Math.max(t, arrives(k) + RESEND);
    return t;
  };

  function lane(top: number, now: number, seyd: boolean): number {
    const small = w < 620;
    const cell = small ? 5 : 12, gap = small ? 2 : 3, tall = small ? 26 : 40;
    const pieces = seyd ? PIECES + 1 : PIECES;
    const size = pieces * (cell + gap);
    const gate = w - size - 6;
    const newest = Math.floor((now - TRANSIT) / EVERY);
    g.globalAlpha = 0.22; g.strokeStyle = ink; g.lineWidth = 1;
    g.beginPath(); g.moveTo(0, top + tall + 13.5); g.lineTo(w, top + tall + 13.5); g.stroke();
    // The frame at the head of the tunnel's queue; the ones behind it stop in line.
    let head = Infinity;
    if (!seyd) for (let n = newest - 6; n <= newest; n++) if (now < released(n)) { head = n; break; }
    let shown = newest;
    for (let n = newest - 6; n <= now / EVERY; n++) {
      const t = (now - n * EVERY) / TRANSIT;
      if (t < 0) continue;
      const free = seyd ? arrives(n) : released(n);
      if (now >= free + 0.28) continue;
      const waiting = t >= 1 && now < free;
      if (waiting) shown = Math.min(shown, n - 1);
      const stop = n > head ? gate - (n - head) * (size + (small ? 4 : 8)) : gate;
      const x = Math.min(Math.min(1, t) * gate, stop);
      const fade = now > free ? 1 - (now - free) / 0.28 : Math.min(1, t * 8);
      const gone = lost(n);
      for (let p = 0; p < pieces; p++) {
        const px = x + p * (cell + gap), spare = p === PIECES;
        const missing = p === gone && t > LOST_AT;
        const rebuilt = missing && seyd && t > 0.8;
        g.globalAlpha = fade * (spare ? 0.95 : seyd ? 0.85 : waiting ? 0.9 : 0.5);
        if (missing && !rebuilt) {
          const fall = Math.min(1, (t - LOST_AT) * 6);
          g.strokeStyle = warn; g.lineWidth = 1.5; g.strokeRect(px + 0.75, top + 0.75, cell - 1.5, tall - 1.5);
          if (fall < 1) { g.globalAlpha = fade * (1 - fall); g.fillStyle = warn; g.fillRect(px, top + fall * 34, cell, tall); }
        } else if (spare) {
          g.strokeStyle = live; g.lineWidth = 1.5; g.strokeRect(px + 0.75, top + 0.75, cell - 1.5, tall - 1.5);
        } else {
          g.fillStyle = rebuilt ? faint : seyd ? live : ink;
          g.fillRect(px, top, cell, tall);
        }
      }
    }
    g.globalAlpha = 1;
    return newest - shown;
  }
  const say = (el: HTMLElement, behind: number): void => {
    const text = behind <= 0 ? 'Picture is current' : `${behind} ${behind === 1 ? 'frame' : 'frames'} behind`;
    if (el.textContent !== text) { el.textContent = text; el.classList.toggle('late', behind > 0); }
  };
  function draw(now: number): void {
    [tunnel, ours].forEach((l, i) => {
      g = pens[i];
      g.clearRect(0, 0, w, h);
      say(l.state, lane(4, now, i === 1));
    });
  }

  let now = 40 * EVERY, last = 0, raf = 0, visible = false;
  const still = matchMedia('(prefers-reduced-motion: reduce)');
  const tick = (t: number): void => { raf = 0; now += Math.min(0.05, (t - last) / 1000 || 0); last = t; draw(now); run(); };
  const run = (): void => { if (!raf && visible && !document.hidden && !still.matches) raf = requestAnimationFrame(tick); };
  const wake = (): void => { last = performance.now(); run(); };
  // The still picture for reduced motion: the tunnel waiting, Seyd already past it.
  const pose = (): void => { read(); if (still.matches) now = arrives(35) + RESEND * 0.8; draw(now); };
  pose();
  new ResizeObserver(pose).observe(canvas);
  new IntersectionObserver(([e]) => { visible = e.isIntersecting; if (visible) wake(); }).observe(canvas);
  document.addEventListener('visibilitychange', wake);
  still.addEventListener('change', () => { pose(); wake(); });
}
