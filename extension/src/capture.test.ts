// SPDX-License-Identifier: GPL-3.0-or-later

import { beforeEach, describe, expect, it, vi } from 'vitest';

import type { CaptureCost, EncodedCapture, StartedCapture } from './capture.js';

const writeBytes = vi.hoisted(() => vi.fn<(path: string, bytes: unknown) => Promise<void>>());

// Only what loading the module touches: nothing here reads a pixel.
vi.mock('gi://Clutter', () => ({ default: {} }));
vi.mock('gi://Cogl', () => ({ default: {} }));
vi.mock('gi://Gio', () => ({ default: { _promisify: () => {}, FileCreateFlags: { NONE: 0 } } }));
vi.mock('gi://GLib', () => ({ default: {} }));
vi.mock('gi://Mtk', () => ({ default: {} }));
vi.mock('gi://Shell', () => ({ default: { Screenshot: class {} } }));
vi.mock('resource:///org/gnome/shell/ui/main.js', () => ({}));
vi.mock('system', () => ({ default: {} }));
vi.mock('./shellCompat.js', () => ({}));
vi.mock('./units.js', () => ({}));
vi.mock('./files.js', () => ({ writeBytes }));

const { startEncoded } = await import('./capture.js');

const AHEAD: CaptureCost = { paintMs: 0, readMs: 1, encodeMs: 2 };
const INSTEAD: CaptureCost = { paintMs: 0, readMs: 3, encodeMs: 4 };

describe('a capture confirmed with its picture encoded ahead', () => {
    const instead = vi.fn((): StartedCapture => ({ pixels: null, written: Promise.resolve(INSTEAD) }));
    beforeEach(() => {
        instead.mockClear();
        writeBytes.mockReset().mockResolvedValue(undefined);
    });

    function encoded(png: EncodedCapture['png']): EncodedCapture {
        return { pixels: null, png };
    }

    it('writes what was encoded', async () => {
        const png = Promise.resolve({ bytes: 'png' as never, cost: AHEAD });
        await expect(startEncoded(encoded(png), '/spool/1.png', instead).written).resolves.toBe(AHEAD);
        expect(writeBytes.mock.calls[0]!.slice(0, 2)).toEqual(['/spool/1.png', 'png']);
        expect(instead).not.toHaveBeenCalled();
    });

    it('is made from the frozen screen when that encode fails after all', async () => {
        const png = Promise.reject(new Error('no encoder'));
        await expect(startEncoded(encoded(png), '/spool/1.png', instead).written).resolves.toBe(INSTEAD);
        expect(writeBytes).not.toHaveBeenCalled();
    });

    it('fails when its file cannot be written, and is not made twice', async () => {
        writeBytes.mockRejectedValue(new Error('disk full'));
        const png = Promise.resolve({ bytes: 'png' as never, cost: AHEAD });
        await expect(startEncoded(encoded(png), '/spool/1.png', instead).written).rejects.toThrow('disk full');
        expect(instead).not.toHaveBeenCalled();
    });
});
