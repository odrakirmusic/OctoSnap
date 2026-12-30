// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * `keepOnMonitor`, which keeps the countdown's ring and hint on the screen they belong to
 * when the selection they are centred on sits at an edge.
 */

import { describe, expect, it } from 'vitest';

import { keepOnMonitor, rect } from './selection.js';

const left = rect(0, 0, 1920, 1080);
const right = rect(1920, 0, 1280, 1024);

describe('keepOnMonitor', () => {
    it('leaves a box that fits alone', () => {
        const box = rect(800, 400, 280, 200);
        expect(keepOnMonitor(box, [940, 480], [left, right])).toEqual(box);
    });

    it('lifts a box off the bottom edge', () => {
        // A ring centred on a 60 px strip at the bottom of a 1080 screen.
        expect(keepOnMonitor(rect(820, 970, 280, 196), [960, 1050], [left, right])).toEqual(
            rect(820, 884, 280, 196),
        );
    });

    it('keeps a box in the corner off the neighbouring monitor', () => {
        expect(keepOnMonitor(rect(1800, -40, 280, 196), [1900, 20], [left, right])).toEqual(
            rect(1640, 0, 280, 196),
        );
    });

    it('uses the monitor holding the anchor, not the first one', () => {
        expect(keepOnMonitor(rect(3100, 950, 280, 196), [3150, 1000], [left, right])).toEqual(
            rect(2920, 828, 280, 196),
        );
    });

    it('keeps the top-left corner of a box larger than the monitor', () => {
        expect(keepOnMonitor(rect(-50, -50, 2000, 1200), [10, 10], [left])).toEqual(
            rect(0, 0, 2000, 1200),
        );
    });

    it('leaves a box whose anchor is on no monitor', () => {
        const box = rect(5000, 5000, 280, 196);
        expect(keepOnMonitor(box, [5100, 5100], [left, right])).toEqual(box);
    });
});
