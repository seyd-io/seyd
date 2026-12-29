// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// Landing page: the hero scene, the two video lanes, the tabs
// and one line saying whether the public demo camera is free. The text is
// complete without any of them. Old links of the form /?robot=<id> are forwarded to the pilot page.
import { mountThemeSwitch } from '@seyd/theme';
import { mountVideoLanes } from './video-lanes';

const DEMO_ROBOT = 'seyd-demo';
const params = new URLSearchParams(location.search);
if (params.get('robot')) location.replace(`./pilot/${location.search}`);

mountThemeSwitch(document.getElementById('theme-switch')!);

const el = (id: string): HTMLElement => document.getElementById(id)!;
mountVideoLanes(
  { canvas: el('lane-tunnel') as HTMLCanvasElement, state: el('s-tunnel') },
  { canvas: el('lane-seyd') as HTMLCanvasElement, state: el('s-seyd') },
);
// Three.js is most of the page's weight, so it loads after the text is up.
// Without WebGL the hero is its text on the dark ground.
void import('./loop-scene')
  .then((m) => m.mountLoopScene(el('stage'), { operator: el('l-operator'), network: el('l-network'), link: el('l-link'), ship: el('l-ship'), rov: el('l-rov') }))
  .catch((e) => console.warn('hero scene unavailable:', e));

// ── the demo camera's state, from the public robot list ──────────────────
const local = location.hostname === 'localhost' || location.hostname === '127.0.0.1';
const signalUrl = params.get('signal') ?? (local ? 'ws://localhost:8080/ws' : null);
const api = signalUrl ? signalUrl.replace(/^ws/, 'http').replace(/\/ws$/, '') : '';
if (params.get('signal')) {
  const link = document.getElementById('demo-link') as HTMLAnchorElement;
  link.href += `&signal=${encodeURIComponent(params.get('signal')!)}`;
}

interface Robot { robot_id: string; online: boolean; sessions?: { role: string }[] }

async function showDemoState(): Promise<void> {
  try {
    const r = await fetch(`${api}/api/v1/robots`);
    if (!r.ok) return;
    const robot = ((await r.json()) as { robots: Robot[] }).robots.find((x) => x.robot_id === DEMO_ROBOT);
    const driven = robot?.sessions?.some((s) => s.role === 'driver');
    const line = document.getElementById('demo-status')!;
    line.hidden = false;
    line.textContent = !robot?.online
      ? 'The demo camera is offline right now.'
      : driven ? 'Someone is steering the demo camera now, but you can watch.' : 'The demo camera is online and free to steer.';
  } catch { /* no line, rather than a wrong one */ }
}
void showDemoState();
setInterval(() => { if (!document.hidden) void showDemoState(); }, 30_000);

// ── tabs (click, arrow keys, Home and End), one set per tablist ─────────
for (const list of document.querySelectorAll('[role="tablist"]')) {
  const tabs = [...list.querySelectorAll<HTMLButtonElement>('[role="tab"]')];
  const select = (tab: HTMLButtonElement): void => {
    for (const t of tabs) {
      const on = t === tab;
      t.setAttribute('aria-selected', String(on));
      t.tabIndex = on ? 0 : -1;
      document.getElementById(t.getAttribute('aria-controls')!)!.hidden = !on;
    }
  };
  tabs.forEach((tab, i) => {
    tab.addEventListener('click', () => select(tab));
    tab.addEventListener('keydown', (e) => {
      const to = { ArrowLeft: i - 1, ArrowRight: i + 1, Home: 0, End: tabs.length - 1 }[e.key];
      if (to === undefined) return;
      e.preventDefault();
      const next = tabs[(to + tabs.length) % tabs.length];
      select(next);
      next.focus();
    });
  });
}
