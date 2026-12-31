// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// Landing page: the hero scene, the two video lanes, the tabs
// and the list of robots anyone may drive now. The text is
// complete without any of them. Old links of the form /?robot=<id> are forwarded to the pilot page.
import { mountThemeSwitch } from '@seyd/theme';
import { mountVideoLanes } from './video-lanes';

const params = new URLSearchParams(location.search);
if (params.get('robot')) location.replace(`./pilot/${location.search}`);

mountThemeSwitch(document.getElementById('theme-switch')!);

const el = (id: string): HTMLElement => document.getElementById(id)!;
mountVideoLanes(
  { canvas: el('lane-tunnel') as HTMLCanvasElement, state: el('s-tunnel') },
  { canvas: el('lane-seyd') as HTMLCanvasElement, state: el('s-seyd') },
);
// Three.js is most of the page's weight, so it loads after the text is up.
// Without WebGL the hero is its text on the dark ground, without the buttons for its places.
void import('./loop-scene')
  .then((m) => m.mountLoopScene(el('stage'), { operator: el('l-operator'), network: el('l-network'), link: el('l-link'), uplink: el('l-uplink'), station: el('l-station'), machine: el('l-machine') },
    [...document.querySelectorAll<HTMLButtonElement>('#places button')]))
  .then(() => { el('places').hidden = false; })
  .catch((e) => console.warn('hero scene unavailable:', e));

// ── the robots anyone may drive, from the public robot list ──────────────
const local = location.hostname === 'localhost' || location.hostname === '127.0.0.1';
const signalUrl = params.get('signal') ?? (local ? 'ws://localhost:8080/ws' : null);
const api = signalUrl ? signalUrl.replace(/^ws/, 'http').replace(/\/ws$/, '') : '';

interface Robot { robot_id: string; online: boolean; sessions?: { role: string }[] }

/** What our own demo robots are. Any other public robot goes by its id. */
const KNOWN: Record<string, [name: string, about: string]> = {
  'seyd-sim-drone': ['Simulated drone', 'Fly over a small island and through ten rings. Nothing can break.'],
  'seyd-demo': ['Steerable camera', 'A real camera in a real room. Pan, tilt and zoom.'],
  'seyd-tello': ['Small drone', 'A real drone, flown indoors.'],
};

function row(r: Robot): HTMLLIElement {
  const driven = r.sessions?.some((s) => s.role === 'driver') ?? false;
  const [name, about] = KNOWN[r.robot_id] ?? [r.robot_id, ''];
  const li = document.createElement('li');
  const add = (parent: HTMLElement, tag: string, text: string, cls = ''): HTMLElement => {
    const e = document.createElement(tag);
    e.textContent = text; if (cls) e.className = cls;
    parent.append(e); return e;
  };
  const what = add(li, 'div', '');
  add(what, 'h3', name);
  if (about) add(what, 'p', about);
  add(li, 'span', driven ? 'Someone is driving' : 'Free to drive', driven ? 'taken' : 'free');
  const a = add(li, 'a', driven ? 'Watch' : 'Drive', driven ? 'button' : 'button primary') as HTMLAnchorElement;
  a.href = `./pilot/?robot=${encodeURIComponent(r.robot_id)}${params.get('signal') ? `&signal=${encodeURIComponent(params.get('signal')!)}` : ''}`;
  a.setAttribute('aria-label', `${a.textContent}: ${name}`);
  return li;
}

const list = el('robots');
let shown = '';
async function showRobots(): Promise<void> {
  let rows: HTMLLIElement[];
  try {
    const res = await fetch(`${api}/api/v1/robots`);
    if (!res.ok) throw new Error(String(res.status));
    const online = ((await res.json()) as { robots: Robot[] }).robots.filter((r) => r.online);
    // The ones we can describe first, in the order above.
    const rank = (r: Robot): number => { const i = Object.keys(KNOWN).indexOf(r.robot_id); return i < 0 ? 99 : i; };
    rows = online.sort((x, y) => rank(x) - rank(y) || x.robot_id.localeCompare(y.robot_id)).map(row);
  } catch { rows = []; }
  if (!rows.length) {
    const li = document.createElement('li');
    li.className = 'none';
    li.textContent = 'No robot is online right now. Our demo robots come and go, so try again later.';
    rows = [li];
  }
  // Only when something changed, so that it never moves under a finger or loses the focus.
  const now = rows.map((r) => r.outerHTML).join('');
  if (now === shown) return;
  shown = now;
  list.replaceChildren(...rows);
}
void showRobots();
setInterval(() => { if (!document.hidden) void showRobots(); }, 10_000);
document.addEventListener('visibilitychange', () => { if (!document.hidden) void showRobots(); });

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
