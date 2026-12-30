#!/usr/bin/env python3
# Copyright 2026 Anton Gravestam
# SPDX-License-Identifier: Apache-2.0
"""Seyd's own transport against WebRTC, on the same picture and the same link.

ADR 0014, step 1. A test robot (src/) encodes a moving 720p picture live and
sends it over one of the two. A headless Chrome shows it, and the page reads the
picture's number off the screen canvas or video element. Delay is from "picture
ready to encode" to "first seen on the page", on one machine's clock. It holds
the encoder, the link, the buffers and the decoder, but no camera and no screen.

    cargo build --release --manifest-path tools/transport-compare/Cargo.toml
    tools/.venv/bin/python3 tools/transport-compare/compare.py \\
        --signal wss://…/ws --robot seyd-sim --key .seyd-sim.key \\
        --rtt 20,80,150 --loss 0,1,5,5b --out runs.jsonl

The results of 2026-12-30 are beside this file and explained in ADR 0014.

`--loss 5b` loses the same 5 % in bursts of four packets on average. Loss and
delay apply both ways. `--kbps 1500` narrows the link, with a 200 ms queue.
`--runs seyd,seyd:0,webrtc:0` names the transports with the time each is asked
to hold a frame, in ms; `seyd` alone uses the profile's. `webrtc:eager` also asks
Chrome, from the sender, to show each picture at once. `product` is WebRTC as
the SDKs have it. Needs macOS (it binds
beside the robot's port, as link-shaper.py does) and the SDK built in
sdks/js/core/dist.
"""
import argparse, asyncio, http.server, json, os, pathlib, random, shutil
import signal, socket, subprocess, tempfile, threading, time, urllib.parse, urllib.request

import websockets

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parents[1]
CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
WEB, DEBUG, ROBOT_HTTP = 9320, 9420, 4700


def lan_ip():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.connect(("192.0.2.1", 9))
    return s.getsockname()[0]


class Link(asyncio.DatagramProtocol):
    """Loss, delay and an optional rate limit in front of a UDP port."""

    def __init__(self, upstream, loss, rtt_ms, kbps, seed):
        self.upstream, self.kbps, self.delay = upstream, kbps, rtt_ms / 2000
        self.burst = loss.endswith("b")
        self.loss = float(loss.rstrip("b")) / 100
        self.rng, self.flows = random.Random(seed), {}
        self.bad = {"up": False, "down": False}
        self.free = {"up": 0.0, "down": 0.0}
        self.sent = self.lost = self.queue_dropped = 0

    def connection_made(self, transport):
        self.transport = transport

    def lose(self, way):
        if not self.burst:
            return self.rng.random() < self.loss
        # Leaves a bad spell one time in four, so spells last four packets.
        if self.bad[way]:
            self.bad[way] = self.rng.random() >= 0.25
        else:
            self.bad[way] = self.rng.random() < 0.25 * self.loss / (1 - self.loss)
        return self.bad[way]

    def carry(self, way, size, deliver, *args):
        loop = asyncio.get_running_loop()
        self.sent += 1
        now = at = loop.time()
        if self.kbps and way == "down":
            start = max(now, self.free[way])
            if start - now > 0.2:
                self.queue_dropped += 1
                return
            at = self.free[way] = start + size * 8 / (self.kbps * 1000)
        if self.lose(way):
            self.lost += 1
            return
        loop.call_at(at + self.delay, self.hand_over, deliver, *args)

    def hand_over(self, deliver, *args):
        if not self.transport.is_closing():
            deliver(*args)

    def datagram_received(self, data, addr):
        asyncio.ensure_future(self.forward(data, addr))

    async def forward(self, data, addr):
        if addr not in self.flows:
            made = self.flows[addr] = asyncio.get_running_loop().create_future()
            link = self

            class Back(asyncio.DatagramProtocol):
                def datagram_received(self, data, _):
                    link.carry("down", len(data), link.transport.sendto, data, addr)

            made.set_result((await asyncio.get_running_loop().create_datagram_endpoint(Back, remote_addr=self.upstream))[0])
        flow = await self.flows[addr]
        self.carry("up", len(data), flow.sendto, data)


class Page(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        # A page about to connect the product's WebRTC asks for the link to the
        # address the robot just chose.
        if self.path.startswith("/link?to="):
            host, port = self.path.split("=", 1)[1].rsplit(":", 1)
            there = Page.open_link((host, int(port))).encode()
            self.send_response(200)
            self.send_header("content-length", str(len(there)))
            self.end_headers()
            self.wfile.write(there)
        else:
            super().do_GET()

    def translate_path(self, path):
        path = path.split("?")[0]
        return str(HERE / "page.html") if path == "/" else str(REPO / "sdks/js/core") + path


async def chrome_tab(url):
    req = urllib.request.Request(f"http://127.0.0.1:{DEBUG}/json/new?about:blank", method="PUT")
    tab = json.load(urllib.request.urlopen(req))
    ws = await websockets.connect(tab["webSocketDebuggerUrl"], max_size=None)
    ids = iter(range(1, 1 << 30))

    async def call(method, **params):
        i = next(ids)
        await ws.send(json.dumps({"id": i, "method": method, "params": params}))
        while True:
            m = json.loads(await ws.recv())
            if m.get("id") == i:
                return m.get("result", {})

    async def js(expression):
        r = await call("Runtime.evaluate", expression=expression, awaitPromise=True, returnByValue=True)
        return r.get("result", {}).get("value")

    await call("Page.navigate", url=url)
    return js, tab["id"]


def judge(shown, offset, frames, begin, end):
    """Numbers over the pictures shown between two page times."""
    made = {n: at for n, at, *_ in frames}
    seen = [(t, n, whole) for n, t, whole in shown if begin <= t <= end]
    good = [(t, n) for t, n, whole in seen if whole]
    delays = sorted(t + offset - made[n] for t, n in good if n in made)
    marks = [begin] + [t for t, _ in good] + [end]
    gaps = [b - a for a, b in zip(marks, marks[1:])]
    total = [f for f in frames if begin <= f[1] - offset <= end]
    pick = lambda p: round(delays[min(len(delays) - 1, int(len(delays) * p))], 1) if delays else None
    return {
        "delay_p50": pick(0.5), "delay_p95": pick(0.95),
        # Standing still: what a gap between whole pictures has beyond 100 ms.
        "frozen_ms": round(sum(g - 100 for g in gaps if g > 100)), "longest_gap": round(max(gaps)),
        "shown_pct": round(100 * len({n for _, n in good}) / max(1, len(total)), 1),
        "damaged": len({n for t, n, whole in seen if not whole}),
        "sent_kbps": round(sum(f[2] for f in total) * 8 / (end - begin)),
        "keyframes": sum(1 for f in total if f[3]), "asked_kbps": total[-1][4] if total else None,
    }


async def run(a, what, loss, rtt, seed):
    transport, _, hold = what.partition(":")
    ip, procs, ends, tab = lan_ip(), [], [], None
    env = {"RUST_LOG": "warn", **os.environ}
    args = [str(HERE / "target/release/transport-compare"), "--transport", transport, "--http", str(ROBOT_HTTP)]
    log = open(a.log, "ab") if a.log else subprocess.DEVNULL
    try:
        if transport != "webrtc":
            args[2] = "seyd"
            args += ["--signal", a.signal, "--robot", a.robot, "--key", a.key, "--profile", a.profile]
            front, back = ((ip, 4600), None) if transport == "product" else (("127.0.0.1", 4433), (ip, 4433))
        else:
            front, back = (ip, 4600), ("127.0.0.1", 4533)
            args += ["--candidate", f"{ip}:4600", "--eager", str(int(hold == "eager"))]
            hold = "0" if hold == "eager" else hold
        robot = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=log, env=env, start_new_session=True)
        procs.append(robot)
        line = await asyncio.wait_for(asyncio.to_thread(robot.stdout.readline), 25)
        if line.strip() != b"ready":
            raise RuntimeError("the robot did not start")
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sock.bind(front)
        end, link = await asyncio.get_running_loop().create_datagram_endpoint(
            lambda: Link(back, loss, rtt, a.kbps, seed), sock=sock)
        ends.append(end)

        def open_link(robot):
            link.upstream = robot
            return f"{ip}:4600"
        Page.open_link = staticmethod(open_link)
        query = {"transport": transport, **({"hold": hold} if hold else {})}
        if transport != "webrtc":
            api = a.signal.replace("wss:", "https:").replace("ws:", "http:").removesuffix("/ws")
            query |= {"signal": a.signal, "robot": a.robot}
            if api.startswith("https:"):  # a local cloud takes pilots without one
                req = urllib.request.Request(api + "/api/v1/session-tokens",
                                             json.dumps({"robot_id": a.robot, "scope": "drive"}).encode(),
                                             {"content-type": "application/json"})
                query["token"] = json.load(await asyncio.to_thread(urllib.request.urlopen, req))["token"]
        else:
            query["offer"] = f"http://127.0.0.1:{ROBOT_HTTP}/offer"
        js, tab = await chrome_tab(f"http://localhost:{WEB}/?" + urllib.parse.urlencode(query))
        for _ in range(100):
            if (await js("window.R ? R.shown.length : 0") or 0) > 10:
                break
            await asyncio.sleep(0.25)
        else:
            raise RuntimeError(f"no video ({await js('R.state')})")
        await asyncio.sleep(a.settle)
        sent, lost, dropped = link.sent, link.lost, link.queue_dropped
        begin = await js("performance.now()")
        await asyncio.sleep(a.seconds)
        end_t = await js("performance.now()")
        await asyncio.sleep(0.6)
        shown, offset = await js("[R.shown, R.offset]")
        frames = json.load(await asyncio.to_thread(urllib.request.urlopen, f"http://127.0.0.1:{ROBOT_HTTP}/frames"))
        r = judge(shown, offset, frames, begin, end_t)
        r["packets_lost_pct"] = round(100 * (link.lost - lost) / max(1, link.sent - sent), 1)
        r["queue_dropped"] = link.queue_dropped - dropped
        return r
    finally:
        if tab:
            urllib.request.urlopen(f"http://127.0.0.1:{DEBUG}/json/close/{tab}")
        for e in ends:
            e.close()
        for p in procs:
            os.killpg(p.pid, signal.SIGTERM)
            p.wait()


async def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--signal", required=True)
    p.add_argument("--robot", default="seyd-sim")
    p.add_argument("--key", default=str(REPO / ".seyd-sim.key"))
    p.add_argument("--profile", default="balanced")
    p.add_argument("--runs", default="seyd,seyd:0,webrtc:0,webrtc:eager")
    p.add_argument("--rtt", default="20")
    p.add_argument("--loss", default="0")
    p.add_argument("--kbps", type=int, default=0)
    p.add_argument("--repeat", type=int, default=1)
    p.add_argument("--seconds", type=float, default=15)
    p.add_argument("--settle", type=float, default=4)
    p.add_argument("--out")
    p.add_argument("--log", help="the robot's own log")
    a = p.parse_args()
    server = http.server.ThreadingHTTPServer(("127.0.0.1", WEB), Page)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    profile = tempfile.mkdtemp()
    chrome = subprocess.Popen(
        [CHROME, "--headless=new", f"--remote-debugging-port={DEBUG}", f"--user-data-dir={profile}", "--no-first-run",
         "--autoplay-policy=no-user-gesture-required", "--disable-background-timer-throttling",
         "--disable-renderer-backgrounding", "--disable-backgrounding-occluded-windows",
         "--disable-features=LocalNetworkAccessChecks,LocalNetworkAccessChecksWebTransport", "about:blank"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    try:
        await asyncio.sleep(2.5)
        for seed in range(1, a.repeat + 1):
            for rtt in a.rtt.split(","):
                for loss in a.loss.split(","):
                    for what in a.runs.split(","):
                        row = {"run": what, "rtt": int(rtt), "loss": loss, "kbps": a.kbps, "seed": seed, "settle": a.settle}
                        try:
                            row |= await run(a, what, loss, int(rtt), seed)
                        except Exception as e:
                            row["error"] = f"{type(e).__name__}: {e}"
                        print(json.dumps(row), flush=True)
                        if a.out:
                            with open(a.out, "a") as f:
                                f.write(json.dumps(row) + "\n")
    finally:
        os.killpg(chrome.pid, signal.SIGTERM)
        chrome.wait()
        shutil.rmtree(profile, ignore_errors=True)


if __name__ == "__main__":
    asyncio.run(main())
