// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from 'vitest';

import {
    type Screen,
    monitorOfWindow,
    screenForWindow,
    spotOn,
    toApp,
    toStage,
    unitOf,
    unitUnder,
    windowToApp,
    windowToStage,
} from './layout.js';

const rect = (x: number, y: number, width: number, height: number) => ({ x, y, width, height });

/** The logical layout: a laptop at 200 % with an ordinary monitor beside it. */
const LOGICAL: Screen[] = [
    { rect: rect(0, 0, 1920, 1200), unit: 1 },
    { rect: rect(1920, 0, 1920, 1080), unit: 1 },
];
/** The same two in the physical one. */
const PHYSICAL: Screen[] = [
    { rect: rect(0, 0, 3840, 2400), unit: 2 },
    { rect: rect(3840, 0, 1920, 1080), unit: 1 },
];
/** Two at 200 %, the second to the right of the first and further down. */
const BOTH: Screen[] = [
    { rect: rect(0, 0, 3840, 2160), unit: 2 },
    { rect: rect(3840, 600, 2560, 1440), unit: 2 },
];

describe('what one of the app\'s pixels is on the stage', () => {
    it('is one in the logical layout, at any scale', () => {
        for (const scale of [1, 1.25, 1.3333333730697632, 1.5, 2, 3]) expect(unitOf(scale, scale)).toBe(1);
    });

    it('is the scale in the physical one', () => {
        expect(unitOf(1, 1)).toBe(1);
        expect(unitOf(2, 1)).toBe(2);
        expect(unitOf(3, 1)).toBe(3);
    });

    it('is one where a scale is not known', () => {
        expect(unitOf(0, 1)).toBe(1);
        expect(unitOf(2, 0)).toBe(1);
        expect(unitOf(NaN, 1)).toBe(1);
    });
});

describe('a rect between the stage and the app', () => {
    it('is the same rect in the logical layout', () => {
        const r = rect(1801, 33, 401, 299);
        expect(toApp(r, LOGICAL)).toBe(r);
        expect(toStage(r, LOGICAL)).toBe(r);
    });

    it('is half as large in the app at 200 % in the physical one', () => {
        expect(toApp(rect(600, 400, 800, 600), PHYSICAL)).toEqual(rect(300, 200, 400, 300));
        expect(toStage(rect(300, 200, 400, 300), PHYSICAL)).toEqual(rect(600, 400, 800, 600));
    });

    it('keeps the corner of its monitor', () => {
        for (const { rect: whole, unit } of BOTH) {
            const app = toApp(whole, BOTH);
            expect([app.x, app.y]).toEqual([whole.x, whole.y]);
            expect([app.width, app.height]).toEqual([whole.width / unit, whole.height / unit]);
            expect(toStage(app, BOTH)).toEqual(whole);
        }
    });

    it('goes by its own monitor where they differ', () => {
        expect(toApp(rect(4000, 100, 300, 200), PHYSICAL)).toEqual(rect(4000, 100, 300, 200));
        expect(unitUnder(rect(4000, 100, 300, 200), PHYSICAL)).toBe(1);
        expect(unitUnder(rect(100, 100, 300, 200), PHYSICAL)).toBe(2);
    });

    it('comes back where it was from anywhere, over two monitors as well', () => {
        for (const screens of [PHYSICAL, BOTH]) {
            for (let x = -200; x < 6200; x += 74) {
                for (let y = -100; y < 2300; y += 86) {
                    const r = rect(x, y, 644, 482);
                    const there = toStage(toApp(r, screens), screens);
                    // Off every monitor the nearest one may be another in the app's pixels.
                    const on = screens.some(
                        s => x >= s.rect.x && x < s.rect.x + s.rect.width && y >= s.rect.y && y < s.rect.y + s.rect.height,
                    );
                    if (on) expect(there).toEqual(r);
                    else expect([there.width, there.height].every(n => n > 0)).toBe(true);
                }
            }
        }
    });

    it('over the left edge is still that monitor\'s', () => {
        expect(toStage(rect(-20, 100, 400, 300), PHYSICAL)).toEqual(rect(-40, 200, 800, 600));
        expect(toApp(rect(-40, 200, 800, 600), PHYSICAL)).toEqual(rect(-20, 100, 400, 300));
    });

    it('is left alone when there is no monitor', () => {
        const r = rect(1, 2, 3, 4);
        expect(toApp(r, [])).toBe(r);
        expect(toStage(r, [])).toBe(r);
        expect(unitUnder(r, [])).toBe(1);
    });
});

describe('a window', () => {
    it('is turned like any rect where it lies on one monitor', () => {
        const r = rect(932, 556, 1016, 698);
        expect(windowToApp(r, PHYSICAL, PHYSICAL[0])).toEqual(toApp(r, PHYSICAL));
        expect(windowToStage(toApp(r, PHYSICAL), PHYSICAL, PHYSICAL[0])).toEqual(r);
        expect(windowToApp(r, LOGICAL, LOGICAL[0])).toEqual(r);
        expect(windowToStage(r, LOGICAL, LOGICAL[0])).toEqual(r);
    });

    it('goes by the monitor it is drawn for across two of them, whichever its corner is on', () => {
        // 508x349 of its own pixels, most of it on the ordinary monitor and drawn for that,
        // its corner on the one at 200 %.
        const mostly = rect(3672, 852, 508, 349);
        expect(windowToApp(mostly, PHYSICAL, PHYSICAL[1])).toEqual(mostly);
        expect(windowToStage(mostly, PHYSICAL, screenForWindow(mostly, PHYSICAL))).toEqual(mostly);
        // And the same window drawn for the one at 200 %, its corner on the ordinary one.
        const turned: Screen[] = [
            { rect: rect(0, 0, 1920, 1080), unit: 1 },
            { rect: rect(1920, 0, 3840, 2400), unit: 2 },
        ];
        const other = rect(1800, 300, 1016, 698);
        const own = rect(1860, 150, 508, 349);
        expect(windowToApp(other, turned, turned[1])).toEqual(own);
        expect(screenForWindow(own, turned)).toBe(turned[1]);
        expect(windowToStage(own, turned, turned[1])).toEqual(other);
    });

    it('is on the monitor under its middle, and only then on the one with most of it', () => {
        // Its middle is on neither of two that stand apart.
        const apart = [rect(0, 0, 1000, 1000), rect(1400, 0, 1000, 1000)];
        expect(monitorOfWindow(rect(700, 100, 900, 200), apart)).toBe(0);
        expect(monitorOfWindow(rect(900, 100, 1000, 200), apart)).toBe(1);
        // Most of it below the two, and of the rest more on the first.
        const beside = [rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1200)];
        expect(monitorOfWindow(rect(1000, 1000, 1842, 260), beside)).toBe(1);
        expect(monitorOfWindow(rect(1000, 1000, 1842, 480), beside)).toBe(1);
        expect(monitorOfWindow(rect(1000, 980, 1838, 480), beside)).toBe(1);
        expect(monitorOfWindow(rect(400, 980, 1842, 480), beside)).toBe(0);
        expect(monitorOfWindow(rect(5000, 0, 10, 10), beside)).toBeNull();
    });

    it('is turned by the monitor its size there puts it on', () => {
        // The same corner: the small one is on the ordinary monitor still, and the large one has
        // its middle on the one at 200 %.
        const turned: Screen[] = [
            { rect: rect(0, 0, 1920, 1080), unit: 1 },
            { rect: rect(1920, 0, 3840, 2400), unit: 2 },
        ];
        expect(screenForWindow(rect(1440, 471, 480, 42), turned)).toBe(turned[0]);
        expect(screenForWindow(rect(1440, 471, 1000, 84), turned)).toBe(turned[1]);
    });

    it('goes by its corner when the monitor it is drawn for is not known', () => {
        const r = rect(600, 400, 800, 600);
        expect(windowToApp(r, PHYSICAL, undefined)).toEqual(toApp(r, PHYSICAL));
    });
});

// A 4K monitor at 200 % with one at 100 % on either side of it, and the other way about.
describe('spotOn', () => {
    const large = { rect: rect(0, 0, 3840, 2160), unit: 2 };
    const small = { rect: rect(3840, 0, 1920, 1080), unit: 1 };
    const turned = [{ rect: rect(0, 0, 1920, 1080), unit: 1 }, { rect: rect(1920, 0, 3840, 2160), unit: 2 }];

    it('is the place alone when that tells the monitor', () => {
        const at = rect(4300, 300, 240, 160);
        expect(spotOn(at, 1, [large, small])).toEqual({ at });
    });

    // Its middle is over the large one, and is not any more at the size it has there.
    it('has the monitor with it where Mutter leaves a window on the one it comes from', () => {
        const at = rect(3460, 320, 400, 300);
        expect(spotOn(at, 1, [large, small])).toEqual({ at, on: 1 });
    });

    // Left at 1400,780 as 800x600 its middle is below the small one. A step smaller it is on it, at
    // either size, and that is where it went: to and fro between the two until nobody put it back.
    it('is on the window\'s own monitor where Mutter would take it to the other', () => {
        expect(spotOn(rect(1400, 780, 720, 540), 1, turned)).toEqual({ at: rect(1920, 780, 720, 540) });
    });

    it('is the place alone among monitors of one scale, and where there is none', () => {
        const at = rect(3700, 320, 400, 300);
        expect(spotOn(at, 1, [{ ...large, unit: 1 }, small])).toEqual({ at });
        expect(spotOn(at, 2, [large, small])).toEqual({ at });
        expect(spotOn(rect(9000, 0, 400, 300), 1, [large, small])).toEqual({ at: rect(9000, 0, 400, 300) });
    });
});
