// SPDX-License-Identifier: GPL-3.0-or-later

/** The watch on the monitors that what is open for a capture closes by (D234). */

import { describe, expect, it, vi } from 'vitest';

const layout = vi.hoisted(() => ({
    handlers: new Map<number, () => void>(),
    next: 1,
    asked: [] as string[],
}));

vi.mock('gi://Clutter', () => ({ default: {} }));
vi.mock('gi://St', () => ({ default: {} }));
vi.mock('resource:///org/gnome/shell/ui/main.js', () => ({
    layoutManager: {
        connect(signal: string, run: () => void): number {
            layout.asked.push(signal);
            layout.handlers.set(layout.next, run);
            return layout.next++;
        },
        disconnect(id: number): void {
            if (!layout.handlers.delete(id)) throw new Error(`no handler ${id} to disconnect`);
        },
    },
}));

const { untilMonitorsChange } = await import('./host.js');

/** What GNOME Shell does when the monitors change. */
const change = (): void => {
    for (const run of [...layout.handlers.values()]) run();
};

describe('the watch on the monitors', () => {
    it('hears every change until it is ended, and none after', () => {
        let heard = 0;
        const end = untilMonitorsChange(() => {
            heard += 1;
        });
        expect(layout.asked).toEqual(['monitors-changed']);
        change();
        change();
        expect(heard).toBe(2);
        end();
        change();
        expect(heard).toBe(2);
        expect(layout.handlers.size).toBe(0);
    });

    it('is ended once, however often that is asked', () => {
        const end = untilMonitorsChange(() => {});
        end();
        // A second disconnect of the same handler is an error to GNOME Shell.
        expect(() => end()).not.toThrow();
        expect(layout.handlers.size).toBe(0);
    });

    it('can be ended by what it calls', () => {
        let heard = 0;
        const end: () => void = untilMonitorsChange(() => {
            heard += 1;
            end();
        });
        change();
        change();
        expect(heard).toBe(1);
    });
});
