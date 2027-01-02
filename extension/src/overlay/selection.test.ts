// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * These are the cases from `crates/core/src/selection.rs`'s test module, with the same
 * expected values. The point is not coverage for its own sake: the same arithmetic
 * exists in Rust and in TypeScript because the overlay runs in the shell while the
 * editor and history run in the app, and a divergence between them would produce a
 * capture whose pixels disagree with the label the user saw. A divergence should fail
 * here, not ship.
 */

import { describe, expect, it } from 'vitest';

import {
    centreOf,
    clampToMonitor,
    clipToMonitor,
    cycle,
    dimPieces,
    dominantMonitor,
    dragRatio,
    drawnSelection,
    fitToMonitor,
    fixedPoint,
    handleCentre,
    HANDLES,
    hitTest,
    intersect,
    isClick,
    isEmpty,
    middleHalf,
    middleOf,
    monitorOf,
    nudge,
    openingSelection,
    placeIn,
    pointAt,
    reachedBy,
    rect,
    rectFromDrag,
    resizeByHandle,
    resizeByKey,
    resolveRectScale,
    restoredRect,
    scaleLabel,
    setHeight,
    setWidth,
    settledSelection,
    STEP,
    STEP_FAST,
    toPhysical,
    typedSize,
    bufferScale,
    imageScale,
    scalesUnder,
    type Handle,
    type Modifiers,
    type Point,
    type Rect,
    type ScaledMonitor,
} from './selection.js';

const NONE: Modifiers = { aspectLock: false, fromCentre: false };
const ALT: Modifiers = { aspectLock: false, fromCentre: true };
const SHIFT: Modifiers = { aspectLock: true, fromCentre: false };
const SHIFT_ALT: Modifiers = { aspectLock: true, fromCentre: true };

/** Two monitors beside each other, the second the larger one. */
const BESIDE = [
    { rect: rect(0, 0, 1920, 1080), unit: 1 },
    { rect: rect(1920, 0, 2560, 1440), unit: 1 },
];

/** A fixed sequence of whole numbers below `n`, so a failure is the same one every time. */
function sequence(seed: number): (n: number) => number {
    return n => {
        seed = (seed * 1103515245 + 12345) % 2147483648;
        return seed % n;
    };
}

describe('drag normalisation', () => {
    it('spans anchor to pointer when dragging down-right', () => {
        expect(rectFromDrag([100, 100], [300, 250], NONE)).toEqual(rect(100, 100, 200, 150));
    });

    // Getting this wrong gives negative sizes, the most common selection bug there is.
    it('gives the same rect in any direction', () => {
        const expected = rect(100, 100, 200, 150);
        expect(rectFromDrag([300, 250], [100, 100], NONE)).toEqual(expected);
        expect(rectFromDrag([100, 250], [300, 100], NONE)).toEqual(expected);
        expect(rectFromDrag([300, 100], [100, 250], NONE)).toEqual(expected);
    });

    it('treats a zero-length drag as empty, not negative', () => {
        const r = rectFromDrag([50, 50], [50, 50], NONE);
        expect(r).toEqual(rect(50, 50, 0, 0));
        expect(isEmpty(r)).toBe(true);
    });

    it('draws from the centre with Alt', () => {
        expect(rectFromDrag([200, 200], [300, 250], ALT)).toEqual(rect(100, 150, 200, 100));
    });

    it('is symmetric under Alt regardless of direction', () => {
        expect(rectFromDrag([200, 200], [300, 250], ALT)).toEqual(
            rectFromDrag([200, 200], [100, 150], ALT),
        );
    });

    it('locks the ratio by growing the smaller axis', () => {
        const wide = rectFromDrag([0, 0], [320, 10], SHIFT, 16 / 9);
        expect([wide.width, wide.height]).toEqual([320, 180]);
        const tall = rectFromDrag([0, 0], [10, 180], SHIFT, 16 / 9);
        expect([tall.width, tall.height]).toEqual([320, 180]);
    });

    it('does nothing with Shift and no ratio', () => {
        expect(rectFromDrag([0, 0], [200, 30], SHIFT, null)).toEqual(rect(0, 0, 200, 30));
    });

    it('keeps the dominant axis under a square lock', () => {
        const r = rectFromDrag([0, 0], [200, 40], SHIFT, 1);
        expect([r.width, r.height]).toEqual([200, 200]);
    });
});

// D136: the toolbar's lock or ratio outlives a drag without Shift.
describe('the ratio a drag keeps', () => {
    const r = rect(0, 0, 400, 300);

    it('is the one the toolbar set for as long as it is set, Shift or not', () => {
        expect(dragRatio(false, true, 16 / 9, r)).toBe(16 / 9);
        expect(dragRatio(true, true, 16 / 9, r)).toBe(16 / 9);
    });

    it('is the one the selection had when Shift went down, kept while it is held', () => {
        const locked = dragRatio(true, false, null, r);
        expect(locked).toBe(4 / 3);
        expect(dragRatio(true, false, locked, rect(0, 0, 900, 100))).toBe(4 / 3);
    });

    it('goes when Shift comes up, and needs a selection with two sides to start', () => {
        expect(dragRatio(false, false, 4 / 3, r)).toBeNull();
        expect(dragRatio(true, false, null, null)).toBeNull();
        expect(dragRatio(true, false, null, rect(0, 0, 40, 0))).toBeNull();
        // One pulled straight down gave 0, which was kept and never applied.
        expect(dragRatio(true, false, null, rect(0, 0, 0, 60))).toBeNull();
    });

    it('makes a plain drag free, or 16:9 when the toolbar says so', () => {
        const plain = rectFromDrag([0, 0], [300, 40], NONE, dragRatio(false, false, null, r));
        expect([plain.width, plain.height]).toEqual([300, 40]);
        const locked = rectFromDrag([0, 0], [320, 40], SHIFT, dragRatio(false, true, 16 / 9, r));
        expect([locked.width, locked.height]).toEqual([320, 180]);
    });
});

describe('hit testing', () => {
    const r = rect(100, 100, 200, 200);

    it('prefers handles over the interior', () => {
        expect(hitTest(r, [100, 100])).toEqual({ kind: 'handle', handle: 'top-left' });
        expect(hitTest(r, [108, 108])).toEqual({ kind: 'handle', handle: 'top-left' });
        expect(hitTest(r, [200, 200])).toEqual({ kind: 'inside' });
    });

    // Without the overhang, resizing a selection whose corner is at the screen edge is
    // impossible.
    it('lets the handle hit area overhang the selection', () => {
        expect(hitTest(r, [92, 92])).toEqual({ kind: 'handle', handle: 'top-left' });
        expect(hitTest(r, [89, 89])).toEqual({ kind: 'outside' });
    });

    it('reaches every handle at its own centre', () => {
        for (const handle of HANDLES)
            expect(hitTest(r, handleCentre(r, handle))).toEqual({ kind: 'handle', handle });
    });

    it('starts a new selection when there is none', () => {
        expect(hitTest(null, [10, 10])).toEqual({ kind: 'outside' });
    });

    it('starts a new selection on a press outside', () => {
        expect(hitTest(r, [500, 500])).toEqual({ kind: 'outside' });
    });
});

describe('handle resize', () => {
    const r = rect(100, 100, 200, 200);

    it('keeps the opposite corner fixed', () => {
        const out = resizeByHandle(r, 'top-left', [150, 120], NONE);
        expect(out).toEqual(rect(150, 120, 150, 180));
        expect([out.x + out.width, out.y + out.height]).toEqual([300, 300]);
    });

    it('moves only its own edge', () => {
        expect(resizeByHandle(r, 'right', [400, 999], NONE)).toEqual(rect(100, 100, 300, 200));
    });

    // A negative width would be mishandled by every downstream calculation.
    it('flips rather than going negative', () => {
        const out = resizeByHandle(r, 'left', [400, 100], NONE);
        expect(out.x).toBe(300);
        expect(out.width).toBe(100);
        expect(isEmpty(out)).toBe(false);
    });

    it('keeps the anchor corner under a ratio lock', () => {
        const out = resizeByHandle(r, 'bottom-right', [400, 210], SHIFT, 1);
        expect([out.x, out.y]).toEqual([100, 100]);
        expect(out.width).toBe(out.height);
    });

    // D226: measured from the press, so the whole drag is one step, and the formula has to be
    // right in one. It halved the pointer's way when the steps before no longer made up for it.
    it('keeps the edge under the pointer when it resizes from the centre', () => {
        const from = rect(500, 300, 200, 200);
        expect(resizeByHandle(from, 'left', [300, 999], ALT)).toEqual(rect(300, 300, 600, 200));
        expect(resizeByHandle(from, 'top-left', [300, 200], ALT)).toEqual(rect(300, 200, 600, 400));
        expect(resizeByHandle(from, 'right', [660, 0], ALT)).toEqual(rect(540, 300, 120, 200));
        // Past the centre it is the other side, and the same size.
        expect(resizeByHandle(from, 'right', [560, 0], ALT)).toEqual(rect(560, 300, 80, 200));
        // An axis the handle does not move stays as it is, an odd one too.
        expect(resizeByHandle(rect(500, 300, 201, 99), 'bottom', [0, 420], ALT)).toEqual(
            rect(500, 278, 201, 142),
        );
    });

    it('holds the fixed corner when a locked ratio is turned over', () => {
        const from = rect(500, 300, 200, 200);
        expect(resizeByHandle(from, 'bottom-right', [300, 250], SHIFT, 1)).toEqual(rect(300, 100, 200, 200));
        expect(resizeByHandle(from, 'top-left', [900, 600], SHIFT, 1)).toEqual(rect(700, 500, 200, 200));
        expect(resizeByHandle(from, 'right', [400, 0], SHIFT, 1)).toEqual(rect(400, 300, 100, 100));
    });

    it('lets an edge set the other side of a locked ratio, in and out', () => {
        const from = rect(500, 300, 200, 200);
        expect(resizeByHandle(from, 'right', [600, 0], SHIFT, 1)).toEqual(rect(500, 300, 100, 100));
        expect(resizeByHandle(from, 'right', [900, 0], SHIFT, 2)).toEqual(rect(500, 300, 400, 200));
        expect(resizeByHandle(from, 'top', [0, 400], SHIFT, 2)).toEqual(rect(500, 400, 200, 100));
        expect(resizeByHandle(from, 'left', [600, 0], SHIFT, 1)).toEqual(rect(600, 300, 100, 100));
    });

    it('holds its fixed point whatever the handle, the pointer and the ratio', () => {
        const handles = [
            'top-left', 'top', 'top-right', 'right', 'bottom-right', 'bottom', 'bottom-left', 'left',
        ] as const;
        const from = rect(500, 300, 213, 157);
        for (const handle of handles) {
            const [fx, fy] = fixedPoint(from, handle);
            for (const ratio of [null, 1, 16 / 9, 0.5]) {
                for (let x = 380; x <= 820; x += 37) {
                    for (let y = 200; y <= 560; y += 41) {
                        const out = resizeByHandle(from, handle, [x, y], ratio === null ? NONE : SHIFT, ratio);
                        expect([out.x, out.x + out.width]).toContain(fx);
                        expect([out.y, out.y + out.height]).toContain(fy);
                    }
                }
            }
        }
    });
});

describe('clamping and monitor choice', () => {
    it('slides a selection back inside', () => {
        expect(clampToMonitor(rect(1500, 900, 200, 200), rect(0, 0, 1536, 960))).toEqual(
            rect(1336, 760, 200, 200),
        );
    });

    it('shrinks only what cannot fit', () => {
        const monitor = rect(0, 0, 1536, 960);
        expect(clampToMonitor(rect(-50, -50, 5000, 5000), monitor)).toEqual(monitor);
    });

    // Monitor offsets are in logical units, as M0's mixed-scale spike showed.
    it('respects a monitor offset', () => {
        expect(clampToMonitor(rect(1500, 100, 200, 200), rect(1536, 0, 1280, 720))).toEqual(
            rect(1536, 100, 200, 200),
        );
    });

    it('takes the first of two that hold the same share, as Rust does', () => {
        expect(dominantMonitor(rect(1820, 100, 200, 100), BESIDE.map(s => s.rect))).toBe(0);
    });

    it('picks the monitor holding most of the selection', () => {
        const monitors = [rect(0, 0, 1536, 960), rect(1536, 0, 1280, 720)];
        expect(dominantMonitor(rect(1436, 100, 400, 200), monitors)).toBe(1);
        expect(dominantMonitor(rect(1200, 100, 400, 200), monitors)).toBe(0);
        expect(dominantMonitor(rect(10, 10, 100, 100), monitors)).toBe(0);
    });

    it('has no dominant monitor when the selection is on none', () => {
        expect(dominantMonitor(rect(9000, 9000, 10, 10), [rect(0, 0, 1536, 960)])).toBe(null);
    });
});

// TypeScript only: the Rust twin has `clamp_to_monitor` but nothing there draws or resizes.
describe('clipping a drawn or resized selection', () => {
    it('keeps the edge opposite a handle dragged onto the next monitor', () => {
        // Right handle of x=1000 w=500 dragged to 2400; monitor A is 0..1920.
        const before = rect(1000, 100, 500, 300);
        const raw = resizeByHandle(before, 'right', [2400, 250]);
        expect(fixedPoint(before, 'right')).toEqual([1000, 100]);
        expect(clipToMonitor(raw, rect(0, 0, 1920, 1080), fixedPoint(before, 'right'))).toEqual(
            rect(1000, 100, 920, 300),
        );
    });

    it('holds the opposite corner of a corner handle', () => {
        expect(fixedPoint(rect(10, 20, 300, 200), 'top-left')).toEqual([310, 220]);
        expect(fixedPoint(rect(10, 20, 300, 200), 'bottom')).toEqual([10, 20]);
    });

    it('keeps the press point of a square drag past the bottom edge', () => {
        const raw = rectFromDrag([100, 900], [500, 910], { aspectLock: true, fromCentre: false }, 1);
        expect(raw).toEqual(rect(100, 900, 400, 400));
        expect(clipToMonitor(raw, rect(0, 0, 1920, 1080), [100, 900], 1)).toEqual(
            rect(100, 900, 180, 180),
        );
    });

    it('shrinks a locked ratio towards a bottom-right fixed corner', () => {
        expect(clipToMonitor(rect(-200, 100, 400, 200), rect(0, 0, 1920, 1080), [200, 300], 2)).toEqual(
            rect(0, 200, 200, 100),
        );
    });

    it('leaves a selection inside the monitor alone', () => {
        const r = rect(10, 20, 300, 200);
        expect(clipToMonitor(r, rect(0, 0, 1920, 1080), [10, 20], 1.5)).toEqual(r);
    });
});

describe('a ratio kept near an edge', () => {
    const left = BESIDE[0]!.rect;
    const right = BESIDE[1]!.rect;
    const free: Modifiers = { aspectLock: false, fromCentre: false };
    /** A handle taken to `pointer` as the overlay does it: from the press, then cut. */
    const taken = (from: Rect, handle: Handle, pointer: Point, by: Modifiers, ratio: number | null): Rect =>
        drawnSelection({ from, handle }, pointer, BESIDE, by, ratio);

    it('stays on the monitor the pointer is on, whatever the ratio adds', () => {
        // 16:9, its bottom taken down beside the edge to the next monitor: the width it
        // would have to have lies mostly over there.
        const r = taken(rect(1700, 300, 200, 113), 'bottom', [1800, 700], { ...free, aspectLock: true }, 16 / 9);
        expect(r).toEqual(rect(1700, 300, 220, 124));
    });

    it('goes over when the pointer draws it there', () => {
        const r = taken(rect(1700, 300, 200, 113), 'right', [2600, 350], { ...free, aspectLock: true }, 16 / 9);
        expect(r.x).toBe(1920);
    });

    it('never comes to nothing', () => {
        expect(taken(rect(300, 500, 1000, 10), 'right', [349, 505], { ...free, aspectLock: true }, 100))
            .toEqual(rect(300, 500, 49, 1));
        expect(rectFromDrag([0, 0], [20, 0], { ...free, aspectLock: true }, 100)).toEqual(rect(0, 0, 20, 1));
    });

    it('keeps its middle with Alt, as far as the nearer edge lets it', () => {
        const from = rect(1000, 600, 800, 450);
        const r = taken(from, 'left', [700, 800], { aspectLock: true, fromCentre: true }, 16 / 9);
        expect(r).toEqual(rect(947, 570, 907, 510));
        expect(centreOf(r)).toEqual(centreOf(from));
    });

    it('holds still what it says it holds, for any drag', () => {
        const upTo = sequence(7);
        for (let i = 0; i < 20_000; i++) {
            const from = rect(upTo(1800), upTo(1000), 1 + upTo(110), 1 + upTo(70));
            const handle = HANDLES[upTo(HANDLES.length)]!;
            const pointer: Point = [upTo(4480), upTo(1440)];
            const by = { aspectLock: upTo(2) === 1, fromCentre: upTo(2) === 1 };
            const ratio = [1, 16 / 9, 0.5, 40][upTo(4)]!;
            const r = taken(from, handle, pointer, by, ratio);
            const where = JSON.stringify({ from, handle, pointer, by, ratio, r });
            const screen = r.x >= right.x ? right : left;
            expect(r.width >= 0 && r.height >= 0, where).toBe(true);
            expect(r.x >= screen.x && r.y >= screen.y, where).toBe(true);
            expect(r.x + r.width <= screen.x + screen.width && r.y + r.height <= screen.y + screen.height, where).toBe(true);
            // Something one way is something the other.
            if (by.aspectLock) expect(r.width > 0, where).toBe(r.height > 0);
            if (screen !== left || r.width === 0 || r.height === 0) continue;
            const [fx, fy] = by.fromCentre ? centreOf(from) : fixedPoint(from, handle);
            if (by.fromCentre && by.aspectLock) {
                expect(centreOf(r), where).toEqual([fx, fy]);
                // And it is no speck in the middle while the pointer is somewhere else.
                if (ratio < 2 && Math.abs(pointer[0] - fx) > 4 && Math.abs(pointer[1] - fy) > 4 &&
                    fx > 4 && fy > 4) expect(Math.max(r.width, r.height), where).toBeGreaterThan(2);
            }
            if (!by.fromCentre) {
                expect(r.x === fx || r.x + r.width === fx, where).toBe(true);
                expect(r.y === fy || r.y + r.height === fy, where).toBe(true);
            }
        }
    });
});

describe('a drag with Alt and a ratio, most of it on the next monitor', () => {
    it('is a selection there, and no speck in the middle', () => {
        // The pointer goes on, and the selection used to come down to 1x1 where the press was.
        const press: Point = [1800, 700];
        expect(drawnSelection({ press }, [2600, 1200], BESIDE, SHIFT_ALT, 1)).toEqual(rect(1680, 580, 240, 240));
        const over = drawnSelection({ press }, [2900, 1390], BESIDE, SHIFT_ALT, 1);
        // Down it still has the press in its middle.
        expect(over).toEqual(rect(1920, 210, 980, 980));
    });
});

describe('a drag with Alt and a ratio from the edge of the screen', () => {
    const one = [BESIDE[0]!];
    const from = (press: Point, pointer: Point, ratio = 1) =>
        drawnSelection({ press }, pointer, one, SHIFT_ALT, ratio);

    it('begins at that edge, with the press in the middle the other way', () => {
        expect(from([1920, 500], [1800, 400])).toEqual(rect(1800, 440, 120, 120));
        expect(from([500, 1080], [600, 980])).toEqual(rect(450, 980, 100, 100));
        // A press pushed against the edge is a pixel or a few inside it, and came to 2x2.
        expect(from([1919, 300], [1519, 700])).toEqual(rect(1519, 100, 401, 401));
        expect(from([900, 1079], [1300, 679])).toEqual(rect(700, 679, 401, 401));
        expect(from([1917, 300], [1517, 200], 16 / 9)).toEqual(rect(1517, 187, 403, 227));
    });

    it('does not turn over at the first column', () => {
        expect(from([0, 900], [180, 720])).toEqual(rect(0, 810, 180, 180));
        expect(from([0, 900], [181, 719])).toEqual(rect(0, 810, 181, 181));
    });
});

describe('a pointer at the edge of its monitor', () => {
    const one = [BESIDE[0]!];

    it('is at the edge on the last pixel, which is as far as it goes', () => {
        expect(reachedBy([1919, 1079], one)).toEqual([1920, 1080]);
        expect(reachedBy([0, 0], BESIDE)).toEqual([0, 0]);
        expect(reachedBy([1918, 500], BESIDE)).toEqual([1918, 500]);
        expect(reachedBy([4479, 1439], BESIDE)).toEqual([4480, 1440]);
        // Under the first one there is no monitor.
        expect(reachedBy([300, 1439], BESIDE)).toEqual([300, 1439]);
    });

    it('is there in the last half of it, which is rounded to past it', () => {
        expect(reachedBy([1920, 1079], one, [-9, -8])).toEqual([1920, 1080]);
        expect(reachedBy([1920, 1080], one, [-9, -8])).toEqual([1920, 1080]);
        expect(reachedBy([1920, 1080], one)).toEqual([1920, 1080]);
        expect(reachedBy([1921, 500], one)).toEqual([1921, 500]);
    });

    it('is there with a handle that was taken beside its middle, and never past it', () => {
        expect(reachedBy([1910, 500], one, [-6, 4])).toEqual([1904, 504]);
        expect(reachedBy([1919, 1079], one, [-6, -4])).toEqual([1920, 1080]);
        expect([1909, 1911, 1915, 1919].map(x => reachedBy([x, 500], one, [9, 0])[0])).toEqual([1918, 1920, 1920, 1920]);
        expect([10, 8, 3, 0].map(x => reachedBy([x, 500], one, [-9, 0])[0])).toEqual([1, 0, 0, 0]);
    });

    it('goes on where another monitor begins', () => {
        const across = [1918, 1919, 1920, 1921];
        expect(across.map(x => reachedBy([x, 500], BESIDE)[0])).toEqual(across);
        expect(across.map(x => reachedBy([x, 500], BESIDE, [-8, 0])[0])).toEqual([1910, 1911, 1912, 1913]);
        expect(reachedBy([1919, 1079], BESIDE, [-6, -4])).toEqual([1913, 1080]);
        expect(reachedBy([1920, 0], BESIDE, [7, 3])).toEqual([1927, 0]);
        // Lower down the second has nothing beside it.
        expect(reachedBy([1920, 1200], BESIDE, [7, 3])).toEqual([1920, 1203]);
    });
});

describe('a drag along the far edge of the screen that keeps a ratio', () => {
    const one = [BESIDE[0]!];

    it('keeps the corner it holds', () => {
        const wide = { from: rect(700, 300, 1220, 780), handle: 'top-left' } as const;
        const square = { from: rect(1000, 500, 580, 580), handle: 'top-left' } as const;
        for (const y of [1078, 1079]) {
            expect(drawnSelection(wide, [100, y], one, SHIFT, 1220 / 780)).toEqual(rect(231, 0, 1689, 1080));
            expect(drawnSelection(square, [300, y], one, SHIFT, 1)).toEqual(rect(500, 0, 1080, 1080));
            expect(drawnSelection({ press: [1920, 1080] }, [600, y], one, SHIFT, 1)).toEqual(rect(840, 0, 1080, 1080));
        }
        expect(drawnSelection({ press: [1920, 1080] }, [1919, 700], one, SHIFT, 1)).toEqual(rect(1540, 700, 380, 380));
    });

    it('keeps it in the other layout too', () => {
        const twice = [{ rect: rect(0, 0, 3840, 2160), unit: 2 }];
        const r = drawnSelection({ from: rect(1400, 600, 2440, 1560), handle: 'top-left' }, [200, 2159], twice, SHIFT, 1220 / 780);
        expect([r.x + r.width, r.y + r.height]).toEqual([3840, 2160]);
        // The lower edge is two thirds of a pixel of the windows' past the last whole one.
        const thrice = [{ rect: rect(0, 0, 3200, 2000), unit: 3 }];
        expect(drawnSelection({ press: [3102, 2000] }, [273, 1999], thrice, SHIFT, 0.4)).toEqual(rect(2304, 0, 798, 1998));
    });
});

describe('the monitor of a selection that is on none', () => {
    const monitors = BESIDE.map(s => s.rect);

    it('is the nearest', () => {
        expect(monitorOf(rect(-100, 250, 100, 50), monitors)).toBe(0);
        expect(monitorOf(rect(5000, 250, 100, 50), monitors)).toBe(1);
        // Under the first, whose lower edge is higher than the second's.
        expect(monitorOf(rect(300, 1200, 100, 50), monitors)).toBe(0);
        // Over the corner of the second, which is as far from the first.
        expect(monitorOf(rect(1920, -10, 400, 8), monitors)).toBe(1);
        expect(monitorOf(rect(0, 0, 1, 1), [])).toBeNull();
    });

    it('brings it back to the edge it went over', () => {
        expect(settledSelection(rect(-100, 250, 100, 50), BESIDE)).toEqual(rect(0, 250, 100, 50));
        expect(settledSelection(rect(-10, 300, 8, 400), BESIDE)).toEqual(rect(0, 300, 8, 400));
        expect(settledSelection(rect(300, -60, 100, 50), BESIDE)).toEqual(rect(300, 0, 100, 50));
    });

    it('takes a handle turned over beside a stretch no monitor covers', () => {
        const screens = [{ rect: rect(0, 0, 2560, 1440), unit: 1 }, { rect: rect(2560, 480, 1536, 960), unit: 1 }];
        const r = drawnSelection({ from: rect(2000, 50, 560, 300), handle: 'left' }, [2800, 600], screens);
        expect(monitorOf(r, screens.map(s => s.rect))).not.toBeNull();
        expect(dominantMonitor(r, screens.map(s => s.rect))).not.toBeNull();
    });

    it('is the one a straight pull with a ratio was made on', () => {
        // What the pointer drew is nothing wide, and the side the ratio adds decided.
        expect(drawnSelection({ press: [1850, 300] }, [1850, 700], BESIDE, SHIFT, 1)).toEqual(rect(1850, 300, 70, 70));
        expect(drawnSelection({ press: [1850, 300] }, [1851, 700], BESIDE, SHIFT, 1)).toEqual(rect(1850, 300, 70, 70));
        // Along the last pixels of it, where it begins at the edge of the next one.
        expect(drawnSelection({ press: [1920, 300] }, [1919, 700], BESIDE, SHIFT, 1)).toEqual(rect(1520, 300, 400, 400));
        const above = [BESIDE[0]!, { rect: rect(0, 1080, 1920, 1080), unit: 1 }];
        expect(drawnSelection({ press: [300, 1000] }, [700, 1000], above, SHIFT, 1)).toEqual(rect(300, 1000, 80, 80));
    });
});

describe('the largest selection of a ratio in another one', () => {
    it('is in its middle', () => {
        expect(middleOf(rect(480, 270, 960, 540), 1)).toEqual(rect(690, 270, 540, 540));
        expect(middleOf(rect(480, 270, 960, 540), 4)).toEqual(rect(480, 420, 960, 240));
        expect(middleOf(rect(480, 270, 960, 540), null)).toEqual(rect(480, 270, 960, 540));
    });
});

describe('a ratio where the selection does not fit', () => {
    it('is kept, at the largest that does', () => {
        const screen = [{ rect: rect(0, 0, 1920, 1080), unit: 1 }];
        const square = settledSelection(rect(100, 200, 1600, 500), screen, 1, own => setWidth(own, own.width, 1));
        expect(square).toEqual(rect(100, 0, 1080, 1080));
        const typed = settledSelection(
            rect(0, 0, 160, 90), [{ rect: rect(0, 0, 1920, 1200), unit: 1 }], 16 / 9, own => setWidth(own, 5000, 16 / 9));
        expect(typed).toMatchObject({ width: 1920, height: 1080 });
        expect(settledSelection(rect(10, 10, 1920, 1080), [{ rect: rect(0, 0, 1536, 960), unit: 1 }], 16 / 9))
            .toEqual(rect(0, 10, 1536, 864));
    });

    it('takes nothing from one that fits, nor from a free one', () => {
        expect(fitToMonitor(rect(10, 10, 300, 200), rect(0, 0, 1920, 1080), 16 / 9)).toEqual(rect(10, 10, 300, 200));
        expect(fitToMonitor(rect(10, 10, 3000, 200), rect(0, 0, 1920, 1080))).toEqual(rect(0, 10, 1920, 200));
    });
});

describe('whole pixels of the windows\' (D226)', () => {
    const twice = { rect: rect(3840, 600, 2560, 1440), unit: 2 };

    it('are where a selection has its edges, from the corner of its monitor', () => {
        expect(settledSelection(rect(3901, 701, 401, 299), [twice])).toEqual(rect(3902, 702, 402, 300));
        expect(settledSelection(rect(3900, 700, 400, 300), [twice])).toEqual(rect(3900, 700, 400, 300));
        expect(settledSelection(rect(1801, 33, 101, 299), BESIDE)).toEqual(rect(1801, 33, 101, 299));
    });

    it('make a selection that comes from another monitor one size, wherever it is', () => {
        for (let by = 0; by < 50; by++)
            expect(settledSelection(rect(4001 + by, 801 + by, 401, 301), [twice])).toMatchObject({ width: 402, height: 302 });
    });

    it('make at least one of anything, and nothing of nothing', () => {
        expect(settledSelection(rect(3900, 700, 1, 1), [twice])).toMatchObject({ width: 2, height: 2 });
        expect(settledSelection(rect(6399, 2039, 1, 1), [twice])).toEqual(rect(6398, 2038, 2, 2));
        expect(settledSelection(twice.rect, [twice])).toEqual(twice.rect);
        expect(settledSelection(rect(3900, 700, 0, 0), [twice])).toMatchObject({ width: 0, height: 0 });
    });

    it('make a square a square', () => {
        const screen = [{ rect: rect(0, 0, 3840, 2160), unit: 2 }];
        expect(drawnSelection({ press: [101, 100] }, [302, 301], screen, SHIFT, 1)).toEqual(rect(102, 100, 202, 202));
        const upTo = sequence(11);
        for (let i = 0; i < 5000; i++) {
            const press: Point = [upTo(3840), upTo(2160)];
            const pointer: Point = [upTo(3840), upTo(2160)];
            for (const ratio of [1, 4 / 3, 16 / 9]) {
                const r = drawnSelection({ press }, pointer, screen, SHIFT, ratio);
                const [w, h] = [r.width / 2, r.height / 2];
                const where = JSON.stringify({ press, pointer, ratio, r });
                expect(Number.isInteger(w) && Number.isInteger(h), where).toBe(true);
                // One side is the other's, to the nearest pixel.
                if (w > 1 && h > 1)
                    expect(Math.round(h * ratio) === w || Math.round(w / ratio) === h, where).toBe(true);
            }
        }
    });

    it('end before one that is not whole, as at 300 % on a screen 2000 high', () => {
        const screen = [{ rect: rect(0, 0, 3000, 2000), unit: 3 }];
        expect(settledSelection(rect(300, 1750, 600, 300), screen)).toEqual(rect(300, 1698, 600, 300));
        const upTo = sequence(3);
        let r = rect(300, 300, 600, 300);
        for (let i = 0; i < 300; i++) {
            r = settledSelection({ ...r, x: upTo(3000) - 300, y: upTo(2000) - 100 }, screen);
            expect([r.width, r.height]).toEqual([600, 300]);
        }
    });
});

describe('where a drag goes on after Space', () => {
    const r = rect(100, 50, 200, 120);

    it('is the corner or the middle it held', () => {
        expect(placeIn(r, [100, 50])).toEqual([0, 0]);
        expect(placeIn(r, [300, 50])).toEqual([1, 0]);
        expect(placeIn(r, [200, 110])).toEqual([0.5, 0.5]);
        const moved = rect(900, 700, 200, 120);
        expect(pointAt(moved, placeIn(r, [300, 170]))).toEqual([1100, 820]);
        expect(pointAt(moved, placeIn(r, centreOf(r)))).toEqual(centreOf(moved));
    });

    it('is the nearest corner for a press the monitor\'s edge has cut off', () => {
        expect(placeIn(rect(1920, 0, 300, 300), [1800, 20])).toEqual([0, 0]);
        expect(placeIn(rect(10, 10, 0, 50), [10, 60])).toEqual([0, 1]);
    });
});

describe('restoring a remembered selection', () => {
    const monitors = [rect(0, 0, 1920, 1080)];

    it('drops one that is on no monitor any more', () => {
        expect(restoredRect(rect(2200, 100, 400, 300), monitors)).toBe(null);
        expect(restoredRect(null, monitors)).toBe(null);
        expect(restoredRect(undefined, monitors)).toBe(null);
    });

    it('clamps one that is partly on screen', () => {
        expect(restoredRect(rect(1800, 100, 400, 300), monitors)).toEqual(rect(1520, 100, 400, 300));
    });
});

describe('what All-In-One opens with', () => {
    const monitor = rect(1920, 0, 1920, 1200);
    const area = rect(2000, 100, 400, 300);

    it('is the remembered area in every mode but Fullscreen', () => {
        expect(openingSelection(false, area, monitor)).toEqual({ selected: area, replaced: null });
        expect(openingSelection(false, null, monitor)).toEqual({ selected: null, replaced: null });
    });

    it('is the whole monitor in Fullscreen, with the area kept for another mode', () => {
        expect(openingSelection(true, area, monitor)).toEqual({ selected: monitor, replaced: area });
    });

    it('leaves Fullscreen something to give back when no area is remembered', () => {
        expect(openingSelection(true, null, monitor)).toEqual({
            selected: monitor,
            replaced: middleHalf(monitor),
        });
    });
});

describe('typed sizes', () => {
    const r = rect(10, 20, 400, 300);

    it('honours a typed width under a lock', () => {
        expect(typedSize(r, 800, null, 1, 4 / 3)).toEqual(rect(10, 20, 800, 600));
        // Both fields sent, as the toolbar once did: the stale height must not undo it.
        expect(typedSize(r, 800, 300, 1, 4 / 3)).toEqual(rect(10, 20, 800, 600));
    });

    it('honours a typed height under a lock', () => {
        expect(typedSize(r, null, 600, 1, 4 / 3)).toEqual(rect(10, 20, 800, 600));
    });

    it('takes both fields when free, converting from physical pixels', () => {
        expect(typedSize(r, 1000, 500, 2)).toEqual(rect(10, 20, 500, 250));
    });
});

describe('keyboard', () => {
    const r = rect(100, 100, 200, 200);

    it('moves with arrows and resizes with Ctrl-arrows', () => {
        expect(nudge(r, 'right', STEP)).toEqual(rect(101, 100, 200, 200));
        expect(nudge(r, 'up', STEP_FAST)).toEqual(rect(100, 90, 200, 200));
        expect(resizeByKey(r, 'right', STEP)).toEqual(rect(100, 100, 201, 200));
        expect(resizeByKey(r, 'down', STEP_FAST)).toEqual(rect(100, 100, 200, 210));
    });

    // 1x1 is legal per spec/03 §5.1; 0x0 is not.
    it('keeps a locked ratio', () => {
        const wide = rect(0, 0, 1600, 900);
        expect(resizeByKey(wide, 'right', 10, 16 / 9)).toEqual(rect(0, 0, 1610, 906));
        expect(resizeByKey(wide, 'down', 10, 16 / 9)).toEqual(rect(0, 0, 1618, 910));
        expect(resizeByKey(rect(0, 0, 2, 1), 'left', 10, 16 / 9)).toEqual(rect(0, 0, 1, 1));
    });

    it('stops shrinking at one pixel', () => {
        const out = resizeByKey(rect(100, 100, 1, 1), 'left', STEP_FAST);
        expect([out.width, out.height]).toEqual([1, 1]);
    });
});

describe('exact sizes', () => {
    it('anchors a typed size at the top-left', () => {
        const r = rect(100, 100, 200, 200);
        expect(setWidth(r, 640)).toEqual(rect(100, 100, 640, 200));
        expect(setHeight(r, 480)).toEqual(rect(100, 100, 200, 480));
    });

    it('drives the other field from a locked ratio', () => {
        const r = rect(0, 0, 100, 100);
        const byWidth = setWidth(r, 1920, 16 / 9);
        expect([byWidth.width, byWidth.height]).toEqual([1920, 1080]);
        const byHeight = setHeight(r, 1080, 16 / 9);
        expect([byHeight.width, byHeight.height]).toEqual([1920, 1080]);
    });

    it('turns a typed zero into one', () => {
        const r = rect(0, 0, 100, 100);
        expect(setWidth(r, 0).width).toBe(1);
        expect(setHeight(r, -5).height).toBe(1);
    });
});

describe('click versus drag', () => {
    it('treats a short movement as a click', () => {
        expect(isClick([100, 100], [102, 101])).toBe(true);
        expect(isClick([100, 100], [104, 100])).toBe(false);
        expect(isClick([100, 100], [100, 105])).toBe(false);
    });
});

describe('logical to physical', () => {
    // The target machine runs at 1.25, so fractional scale is the common case.
    it('matches the Rust conversion at the target scale', () => {
        expect(toPhysical(rect(0, 0, 1536, 960), 1.25)).toEqual([1920, 1200]);
        expect(toPhysical(rect(0, 0, 512, 384), 1.25)).toEqual([640, 480]);
        expect(toPhysical(rect(0, 0, 512, 384), 2)).toEqual([1024, 768]);
        expect(toPhysical(rect(0, 0, 1280, 800), 1.5)).toEqual([1920, 1200]);

        // The exact float32 approximations Mutter reports, and the sizes `screenshot_area`
        // was measured to produce for them. Rounding outward described a 1920 px panel as
        // 1921 px and predicted 334 where the compositor produced 333. D23.
        expect(toPhysical(rect(0, 0, 1440, 900), 1.3333333730697632)).toEqual([1920, 1200]);
        expect(toPhysical(rect(0, 0, 1152, 720), 1.6666666269302368)).toEqual([1920, 1200]);
        expect(toPhysical(rect(0, 0, 200, 150), 1.3333333730697632)).toEqual([267, 200]);
        expect(toPhysical(rect(0, 0, 200, 150), 1.6666666269302368)).toEqual([333, 250]);
        expect(toPhysical(rect(0, 0, 201, 149), 1.25)).toEqual([251, 186]);
    });

    // Rounding outward: a rect between pixels must grow, or a strip is silently lost.
    it('rounds to nearest, matching the compositor rather than covering the edge', () => {
        // This asserted [127, 127] until 2026-09-08, on the reasoning that a selection
        // should never lose an edge pixel. The reasoning was sound and the rule was still
        // wrong: `screenshot_area` rounds, so covering the edge here only made the twin
        // claim a size the PNG did not have. Measured, then changed. D23.
        expect(toPhysical(rect(0, 0, 101, 101), 1.25)).toEqual([126, 126]);
    });
});

describe('intersect', () => {
    // The two-monitor rig this was found on: 2560x1440 at the origin, 1920x1200 beside it.
    const LEFT = rect(0, 0, 2560, 1440);
    const RIGHT = rect(2560, 0, 1920, 1200);

    it('is the selection itself when it sits inside one monitor', () => {
        const sel = rect(2700, 200, 500, 400);
        expect(intersect(sel, RIGHT)).toEqual(sel);
    });

    it('is null for the monitor the selection never touches', () => {
        // This is the bug: tiling the dim around this rect gave the left monitor a
        // 2700 px wide dim piece on a 2560 px screen, overhanging its neighbour.
        expect(intersect(rect(2700, 200, 500, 400), LEFT)).toBeNull();
    });

    it('splits a selection that spans two monitors at each boundary', () => {
        const sel = rect(2400, 100, 400, 300);
        expect(intersect(sel, LEFT)).toEqual(rect(2400, 100, 160, 300));
        expect(intersect(sel, RIGHT)).toEqual(rect(2560, 100, 240, 300));
    });

    it('treats a shared edge as no overlap rather than a zero-width rect', () => {
        expect(intersect(rect(2560, 0, 100, 100), LEFT)).toBeNull();
    });

    it('clips a selection that overhangs the far edge', () => {
        expect(intersect(rect(4400, 0, 400, 100), RIGHT)).toEqual(rect(4400, 0, 80, 100));
    });
});

describe('dimPieces', () => {
    // The two-monitor rig the reported bug was found on.
    const LEFT = rect(0, 0, 2560, 1440);
    const RIGHT = rect(2560, 0, 1920, 1200);

    /** Area of the overlap of two rects, 0 when they do not overlap. */
    const overlap = (a: Rect, b: Rect): number => {
        const w = Math.min(a.x + a.width, b.x + b.width) - Math.max(a.x, b.x);
        const h = Math.min(a.y + a.height, b.y + b.height) - Math.max(a.y, b.y);
        return w <= 0 || h <= 0 ? 0 : w * h;
    };

    /**
     * The whole contract in one assertion, checked by area rather than by rasterising:
     * inside the monitor, mutually disjoint, and covering everything the selection does
     * not. Any one of those failing is a visible hole or a double-dimmed strip.
     */
    const expectExactCover = (monitor: Rect, selection: Rect | null) => {
        const pieces = dimPieces(monitor, selection);
        const local = rect(0, 0, monitor.width, monitor.height);

        for (const piece of pieces) {
            expect(piece.width).toBeGreaterThanOrEqual(0);
            expect(piece.height).toBeGreaterThanOrEqual(0);
            if (piece.width === 0 || piece.height === 0) continue;
            // Inside the monitor: a piece reaching past the edge dims a neighbour.
            expect(piece.x).toBeGreaterThanOrEqual(0);
            expect(piece.y).toBeGreaterThanOrEqual(0);
            expect(piece.x + piece.width).toBeLessThanOrEqual(monitor.width);
            expect(piece.y + piece.height).toBeLessThanOrEqual(monitor.height);
            expect(overlap(piece, local)).toBe(piece.width * piece.height);
        }

        for (let i = 0; i < pieces.length; i++)
            for (let j = i + 1; j < pieces.length; j++)
                expect(overlap(pieces[i]!, pieces[j]!)).toBe(0);

        const part = selection === null ? null : intersect(selection, monitor);
        const hole = part === null ? 0 : part.width * part.height;
        const covered = pieces.reduce((sum, p) => sum + p.width * p.height, 0);
        expect(covered).toBe(monitor.width * monitor.height - hole);
    };

    it('covers the whole monitor when there is no selection', () => {
        expectExactCover(LEFT, null);
        expect(dimPieces(LEFT, null)[0]).toEqual(rect(0, 0, 2560, 1440));
    });

    it('covers the whole monitor the selection does not touch', () => {
        // The reported bug: this monitor used to get a 2700 px wide piece for a 2560 px
        // screen, overhanging its neighbour and double-dimming a strip of it.
        expectExactCover(LEFT, rect(2700, 200, 500, 400));
        expect(dimPieces(LEFT, rect(2700, 200, 500, 400))[0]).toEqual(rect(0, 0, 2560, 1440));
    });

    it('tiles around a selection on its own monitor', () => {
        const sel = rect(2700, 200, 500, 400);
        expectExactCover(RIGHT, sel);
        // Monitor-local, and these are the numbers measured in the nested shell.
        expect(dimPieces(RIGHT, sel)).toEqual([
            rect(0, 0, 1920, 200),
            rect(0, 600, 1920, 600),
            rect(0, 200, 140, 400),
            rect(640, 200, 1280, 400),
        ]);
    });

    it('tiles around each monitor\u2019s own share of a spanning selection', () => {
        const sel = rect(2400, 100, 400, 300);
        expectExactCover(LEFT, sel);
        expectExactCover(RIGHT, sel);
    });

    it('holds for a selection flush against each edge', () => {
        for (const sel of [
            rect(2560, 0, 400, 300),          // top-left corner of RIGHT
            rect(4080, 900, 400, 300),        // bottom-right corner of RIGHT
            rect(2560, 0, 1920, 1200),        // the whole monitor
            rect(2000, 0, 3000, 1400),        // larger than either monitor
        ]) {
            expectExactCover(RIGHT, sel);
            expectExactCover(LEFT, sel);
        }
    });

    it('holds for a one-pixel selection', () => {
        expectExactCover(RIGHT, rect(3000, 500, 1, 1));
    });
});

describe('scaleLabel', () => {
    it('reads like the Displays panel, not like a float', () => {
        // The value Mutter reports for 4/3 is a float32 approximation, and printing it
        // raw made the user-facing refusal message unreadable.
        expect(scaleLabel(1.3333333730697632)).toBe('133%');
        expect(scaleLabel(1.6666666269302368)).toBe('167%');
        expect(scaleLabel(1.25)).toBe('125%');
        expect(scaleLabel(1)).toBe('100%');
        expect(scaleLabel(2)).toBe('200%');
    });
});

describe('resolveRectScale', () => {
    // The real rig this was found on: a 1.25 laptop panel below a 1.0 external screen,
    // with the panel's origin nowhere near zero.
    const RIG: ScaledMonitor[] = [
        { rect: rect(0, 0, 2560, 1440), scale: 1 },        // DP-6
        { rect: rect(443, 1440, 1536, 960), scale: 1.25 }, // eDP-1
    ];

    it('takes the scale of the monitor holding the rect, not the first one', () => {
        expect(resolveRectScale(rect(200, 200, 400, 300), RIG)).toEqual({
            ok: true, scale: 1, monitor: 0,
        });
        expect(resolveRectScale(rect(600, 1600, 400, 300), RIG)).toEqual({
            ok: true, scale: 1.25, monitor: 1,
        });
    });

    /**
     * `spec/01` §1. Measured: a 600x400 logical rect across this boundary produced a
     * 750x500 PNG while the twin said scale 1, because `screenshot_area` picks its own
     * scale across the span.
     */
    it('refuses a rect spanning two differently-scaled monitors', () => {
        const result = resolveRectScale(rect(300, 1300, 600, 400), RIG);
        expect(result.ok).toBe(false);
        if (!result.ok) expect(result.reason).toContain('different scales');
    });

    /** No ambiguity at equal scale, so a shot across two matched displays is allowed. */
    it('allows a rect spanning two monitors of the same scale', () => {
        const matched: ScaledMonitor[] = [
            { rect: rect(0, 0, 1920, 1080), scale: 1 },
            { rect: rect(1920, 0, 1920, 1080), scale: 1 },
        ];
        // 120 px of the 300 fall left of the seam and 180 right of it, so the dominant
        // monitor is the right-hand one. The scale is what matters here; the index is
        // only there to name a display in the twin.
        expect(resolveRectScale(rect(1800, 100, 300, 200), matched)).toEqual({
            ok: true, scale: 1, monitor: 1,
        });
    });

    it('names the monitor holding most of the rect when scales agree', () => {
        const matched: ScaledMonitor[] = [
            { rect: rect(0, 0, 1920, 1080), scale: 2 },
            { rect: rect(1920, 0, 1920, 1080), scale: 2 },
        ];
        // 250 px of 300 fall on the right-hand monitor.
        expect(resolveRectScale(rect(1870, 100, 300, 200), matched).ok).toBe(true);
        const r = resolveRectScale(rect(1870, 100, 300, 200), matched);
        if (r.ok) expect(r.monitor).toBe(1);
    });

    /**
     * A `previous-area` rect can outlive the layout that produced it: unplug the monitor
     * it was on and it points at nothing. Refusing beats capturing black pixels.
     */
    it('refuses a rect that is off every monitor', () => {
        const result = resolveRectScale(rect(9000, 9000, 100, 100), RIG);
        expect(result.ok).toBe(false);
        if (!result.ok) expect(result.reason).toContain('not on any monitor');
    });

    it('treats a rect touching only a corner as being on that monitor', () => {
        const result = resolveRectScale(rect(2500, 100, 200, 200), RIG);
        expect(result).toEqual({ ok: true, scale: 1, monitor: 0 });
    });
});

describe('scalesUnder', () => {
    const RIG: ScaledMonitor[] = [
        { rect: rect(0, 0, 2560, 1440), scale: 1 },        // DP-6
        { rect: rect(443, 1440, 1536, 960), scale: 1.25 }, // eDP-1
    ];

    it('is the one scale of the one monitor a window is on', () => {
        expect(scalesUnder(rect(100, 100, 800, 600), RIG)).toEqual([1]);
        expect(scalesUnder(rect(600, 1600, 800, 600), RIG)).toEqual([1.25]);
    });

    it('is both, largest first, for a window across the two', () => {
        expect(scalesUnder(rect(600, 1000, 800, 600), RIG)).toEqual([1.25, 1]);
    });

    it('is none for a window on no monitor', () => {
        expect(scalesUnder(rect(3000, 3000, 100, 100), RIG)).toEqual([]);
    });
});

describe('imageScale', () => {
    const frame = { width: 508, height: 349 };

    it('is the monitor\'s scale for a window drawn at it', () => {
        expect(imageScale(frame, { width: 635, height: 436 }, [1.25])).toBe(1.25);
        expect(imageScale(frame, { width: 677, height: 465 }, [1.3333333730697632]))
            .toBe(1.3333333730697632);
        expect(imageScale(frame, { width: 1016, height: 698 }, [2])).toBe(2);
    });

    /** D138, measured: the nested shell's GTK draws a 2x buffer for a 125 % monitor. */
    it('is the whole number above it for a window that cannot draw at a fraction', () => {
        expect(imageScale(frame, { width: 1016, height: 698 }, [1.25])).toBe(2);
    });

    it('is the larger scale for a window across two monitors', () => {
        expect(imageScale(frame, { width: 1016, height: 698 }, [2, 1])).toBe(2);
    });

    /** `captureWindowToFile`'s measurement: a 25 px shadow round a 360x240 window. */
    it('takes an even margin round the window as a margin, not as a scale', () => {
        expect(imageScale({ width: 360, height: 240 }, { width: 410, height: 290 }, [1])).toBe(1);
        expect(imageScale({ width: 360, height: 240 }, { width: 820, height: 580 }, [2])).toBe(2);
    });

    it('is 1 for a buffer at 1 on a finer monitor', () => {
        expect(imageScale(frame, { width: 508, height: 349 }, [2])).toBe(1);
    });

    it('is null for a file that is no scale of the window', () => {
        expect(imageScale(frame, { width: 777, height: 123 }, [1, 2])).toBeNull();
    });

    /**
     * D138, measured in the matrix: Mutter reports the frame, 480x320, and GTK 4's buffer
     * round it has its own shadow, 14 at each side, 12 above and 17 below. Half a logical
     * pixel uneven, which a physical pixel of slack took at 1x and 2x and not at 3x.
     */
    it('takes a client shadow a pixel deeper than it is wide as a margin', () => {
        const drawn = { width: 480, height: 320 };
        expect(imageScale(drawn, { width: 508, height: 349 }, [1])).toBe(1);
        expect(imageScale(drawn, { width: 1016, height: 698 }, [1.25])).toBe(2);
        expect(imageScale(drawn, { width: 1524, height: 1047 }, [2.5])).toBe(3);
        expect(imageScale(drawn, { width: 1524, height: 1047 }, [2.6666667461395264])).toBe(3);
    });
});

describe('bufferScale', () => {
    const buffer = { width: 508, height: 349 };

    it('is the scale at which the file is the buffer exactly', () => {
        expect(bufferScale(buffer, { width: 508, height: 349 }, [1])).toBe(1);
        expect(bufferScale(buffer, { width: 635, height: 436 }, [1.25])).toBe(1.25);
        expect(bufferScale(buffer, { width: 1016, height: 698 }, [1.25])).toBe(2);
        expect(bufferScale(buffer, { width: 1016, height: 698 }, [2, 1])).toBe(2);
        expect(bufferScale(buffer, { width: 508, height: 349 }, [2])).toBe(1);
    });

    /** D138: the nested shell's GTK draws a 3x buffer for a 250 % and an 8/3 monitor. */
    it('is the whole number above a scale over 2 for a window that cannot draw at it', () => {
        expect(bufferScale(buffer, { width: 1524, height: 1047 }, [2.5])).toBe(3);
        expect(bufferScale(buffer, { width: 1524, height: 1047 }, [2.6666667461395264])).toBe(3);
    });

    it('is null for an image with a margin round the buffer', () => {
        expect(bufferScale({ width: 360, height: 240 }, { width: 410, height: 290 }, [1])).toBeNull();
    });
});

describe('the keyboard with no pointer (D137)', () => {
    const MODES = ['area', 'fullscreen', 'window'] as const;

    it('steps forward and back through a list', () => {
        expect(cycle(MODES, 'area', 1)).toBe('fullscreen');
        expect(cycle(MODES, 'window', -1)).toBe('fullscreen');
    });

    it('wraps at both ends, as Tab does', () => {
        expect(cycle(MODES, 'window', 1)).toBe('area');
        expect(cycle(MODES, 'area', -1)).toBe('window');
    });

    it('starts at the first item going forward and the last going back', () => {
        expect(cycle(MODES, null, 1)).toBe('area');
        expect(cycle(MODES, null, -1)).toBe('window');
    });

    it('starts over when the current item has left the list', () => {
        // A window closed while the picker was open is no longer a candidate.
        expect(cycle(['a', 'b'], 'gone', 1)).toBe('a');
    });

    it('has nothing to offer from an empty list', () => {
        expect(cycle([], null, 1)).toBeNull();
    });

    it('starts a selection in the middle half of the monitor', () => {
        expect(middleHalf(rect(0, 0, 1920, 1200))).toEqual(rect(480, 300, 960, 600));
    });

    it('keeps the middle half on a monitor away from the origin', () => {
        expect(middleHalf(rect(1920, -300, 1280, 1024))).toEqual(rect(2240, -44, 640, 512));
    });
});
