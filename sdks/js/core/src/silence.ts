// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0

/** A timer this late means the page itself stood still, and messages may be waiting behind it. */
const LATE_MS = 50;

/**
 * Watches sensor channels that have a deadline (ADR 0018): tells once when a
 * channel has gone without a message for that long, and once when it is back.
 */
export class SilenceWatch {
  private limits = new Map<number, number>();
  private timers = new Map<number, ReturnType<typeof setTimeout>>();
  private silent = new Set<number>();

  constructor(private tell: (channelId: number, silent: boolean) => void) {}

  /** A connection is up: each channel has its deadline from now. A silence told earlier is not told again. */
  start(limits: Map<number, number>): void {
    this.stop();
    this.limits = limits;
    for (const id of limits.keys()) if (!this.silent.has(id)) this.wait(id, limits.get(id)!);
  }

  /** No connection: say nothing until `start`. */
  stop(): void {
    for (const t of this.timers.values()) clearTimeout(t);
    this.timers.clear();
    this.limits = new Map();
  }

  heard(id: number): void {
    const limit = this.limits.get(id);
    if (!limit) return;
    clearTimeout(this.timers.get(id));
    this.wait(id, limit);
    if (this.silent.delete(id)) this.tell(id, false);
  }

  private wait(id: number, ms: number): void {
    const due = performance.now() + ms;
    this.timers.set(id, setTimeout(() => {
      if (performance.now() - due > LATE_MS) { this.wait(id, LATE_MS); return; }
      this.timers.delete(id);
      this.silent.add(id);
      this.tell(id, true);
    }, ms));
  }
}
