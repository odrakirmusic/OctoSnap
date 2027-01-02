// SPDX-License-Identifier: GPL-3.0-or-later

import { beforeEach, describe, expect, it, vi } from 'vitest';

import { SETTLE_AGAIN_MS, SETTLE_MS, type Selecting } from '../ahead.js';
import type { EncodedCapture, FrozenScreen } from '../capture.js';

/** GLib's clock and its timeouts, moved by hand. */
const clock = vi.hoisted(() => {
    let now = 0;
    let last = 0;
    const timers = new Map<number, { at: number; run: () => boolean }>();
    return {
        timers,
        now: () => now,
        add(ms: number, run: () => boolean): number {
            last += 1;
            timers.set(last, { at: now + ms, run });
            return last;
        },
        /** `ms` later, with what was due by then run in its order. */
        pass(ms: number): void {
            const end = now + ms;
            for (;;) {
                const due = [...timers].filter(([, t]) => t.at <= end).sort((a, b) => a[1].at - b[1].at)[0];
                if (due === undefined) break;
                timers.delete(due[0]);
                now = due[1].at;
                due[1].run();
            }
            now = end;
        },
    };
});

/** The encodes begun, each ended by the test. */
const encodes = vi.hoisted(
    () => [] as { frozen: unknown; width: number; end: () => Promise<void>; fail: () => Promise<void> }[],
);

vi.mock('gi://GLib', () => ({
    default: {
        PRIORITY_DEFAULT: 0,
        SOURCE_REMOVE: false,
        get_monotonic_time: () => clock.now() * 1000,
        timeout_add: (_priority: number, ms: number, run: () => boolean) => clock.add(ms, run),
        source_remove: (id: number) => clock.timers.delete(id),
    },
}));
vi.mock('../log.js', () => ({ info: () => {}, error: () => {} }));
vi.mock('../capture.js', () => ({
    encodeFrozenArea(frozen: unknown, rect: { width: number }): EncodedCapture {
        let resolve = (_png: Awaited<EncodedCapture['png']>) => {};
        let reject = (_e: Error) => {};
        const png: EncodedCapture['png'] = new Promise((yes, no) => {
            resolve = yes;
            reject = no;
        });
        encodes.push({
            frozen,
            width: rect.width,
            end: () => {
                resolve({ bytes: {} as never, cost: { paintMs: 0, readMs: 0, encodeMs: 1 } });
                return settled();
            },
            fail: () => {
                reject(new Error('no encoder'));
                return settled();
            },
        });
        return { pixels: null, png };
    },
}));

const { EncodeAhead, encodeUnderWay } = await import('./encodeAhead.js');

/** Every promise that can settle has. */
function settled(): Promise<void> {
    return new Promise(resolve => setTimeout(resolve, 0));
}

function screen(name: string): FrozenScreen {
    return { name } as unknown as FrozenScreen;
}

function selecting(width: number): Selecting {
    const rect = { x: 0, y: 0, width, height: 800 };
    return { rect, scale: 1, cursor: false, mode: 'area', whole: false, restored: false };
}

describe('encoding ahead, across overlays', () => {
    beforeEach(() => {
        expect(encodeUnderWay()).toBeNull();
        encodes.length = 0;
        clock.timers.clear();
    });

    it('begins when the encode an earlier overlay left behind ends', async () => {
        const first = new EncodeAhead(screen('first'));
        first.changed(selecting(1200));
        clock.pass(SETTLE_MS);
        expect(encodes).toHaveLength(1);
        first.destroy();

        // Settled while the first is still being encoded, and never touched again.
        const second = new EncodeAhead(screen('second'));
        second.changed(selecting(1000));
        clock.pass(SETTLE_MS * 3);
        expect(encodes).toHaveLength(1);
        expect(clock.timers.size).toBe(0);
        expect(second.take(selecting(1000))).toBeNull();

        await encodes[0]!.end();
        expect(encodes).toHaveLength(2);
        expect(encodes[1]).toMatchObject({ frozen: { name: 'second' }, width: 1000 });
        expect(second.take(selecting(1000))).not.toBeNull();
        await encodes[1]!.end();
        second.destroy();
    });

    it('waits out what is left when the earlier encode ends before the selection settles', async () => {
        const first = new EncodeAhead(screen('first'));
        first.changed(selecting(1200));
        clock.pass(SETTLE_MS);
        first.destroy();

        const second = new EncodeAhead(screen('second'));
        second.changed(selecting(1000));
        clock.pass(100);
        await encodes[0]!.end();
        clock.pass(SETTLE_MS - 101);
        expect(encodes).toHaveLength(1);
        clock.pass(1);
        expect(encodes).toHaveLength(2);
        await encodes[1]!.end();
        second.destroy();
    });

    it('looks once, however often it was told of the selection meanwhile', async () => {
        const first = new EncodeAhead(screen('first'));
        first.changed(selecting(1200));
        clock.pass(SETTLE_MS);
        first.destroy();

        const second = new EncodeAhead(screen('second'));
        for (const width of [1000, 1010, 1020, 1020]) second.changed(selecting(width));
        clock.pass(SETTLE_MS);
        await encodes[0]!.end();
        expect(encodes.map(e => e.width)).toEqual([1200, 1020]);
        await encodes[1]!.end();
        clock.pass(SETTLE_AGAIN_MS * 2);
        await settled();
        expect(encodes).toHaveLength(2);
        second.destroy();
    });

    it('begins nothing for an overlay that has gone while it waited', async () => {
        const first = new EncodeAhead(screen('first'));
        first.changed(selecting(1200));
        clock.pass(SETTLE_MS);
        first.destroy();

        const second = new EncodeAhead(screen('second'));
        second.changed(selecting(1000));
        clock.pass(SETTLE_MS);
        second.destroy();
        await encodes[0]!.end();
        clock.pass(SETTLE_AGAIN_MS);
        expect(encodes).toHaveLength(1);
    });

    it('begins nothing for a selection confirmed while it waited', async () => {
        const first = new EncodeAhead(screen('first'));
        first.changed(selecting(1200));
        clock.pass(SETTLE_MS);
        first.destroy();

        const second = new EncodeAhead(screen('second'));
        second.changed(selecting(1000));
        clock.pass(SETTLE_MS);
        second.interrupted();
        await encodes[0]!.end();
        clock.pass(SETTLE_AGAIN_MS);
        expect(encodes).toHaveLength(1);
        second.destroy();
    });

    it('encodes the selection it was moved to, once its own first encode has ended', async () => {
        const only = new EncodeAhead(screen('only'));
        only.changed(selecting(1200));
        clock.pass(SETTLE_MS);
        only.changed(selecting(1300));
        clock.pass(SETTLE_AGAIN_MS * 2);
        expect(encodes).toHaveLength(1);
        await encodes[0]!.end();
        expect(encodes.map(e => e.width)).toEqual([1200, 1300]);
        await encodes[1]!.end();
        only.destroy();
    });

    it('lets the next one begin after an encode that failed', async () => {
        const first = new EncodeAhead(screen('first'));
        first.changed(selecting(1200));
        clock.pass(SETTLE_MS);
        first.destroy();

        const second = new EncodeAhead(screen('second'));
        second.changed(selecting(1000));
        clock.pass(SETTLE_MS);
        await encodes[0]!.fail();
        expect(encodes).toHaveLength(2);
        await encodes[1]!.fail();
        // The capture makes its own.
        expect(second.take(selecting(1000))).toBeNull();
        second.destroy();
    });
});
