// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * The app's pixels and the stage's (D226).
 *
 * Mutter lays the stage out in one of two ways. In the logical layout a pixel of the stage is
 * one of a window's own, whatever the monitor's scale, and a picture has `scale` pixels for
 * each. That is GNOME 50's, and that of 46 to 49 with fractional scaling switched on. Without
 * it those four lay the stage out in the monitor's pixels: at 200 % one of a window's pixels
 * is two of the stage's, and a picture has one for each of the stage's. A monitor set to
 * 200 % there keeps that layout when the system moves on to 50.
 *
 * The app only knows its own pixels, the ones GTK measures its windows in: a capture is so
 * many of them wide with `scale` of the picture's to each, a pin is as large as what it was
 * taken from, a recording is cut out of its stream at `scale` times a rect, and a card says
 * how high it is. So a rect or a length is turned into the app's pixels where it leaves the
 * extension and back where one comes in, and everything between is the stage's. In the
 * logical layout both are the same, and nothing is turned.
 *
 * A monitor's corner is the same in both, so that the app finds the monitor's connector by it
 * (`docs/spikes/15-monitor-metadata.md`), and so that every place in the app's pixels is on
 * one monitor at most, at whatever scales they are.
 *
 * Imports nothing from `gi://`, like `place.ts`, to run under Node in the tests.
 */

import { dominantMonitor } from './overlay/selection.js';
import type { Rect } from './place.js';

/** A monitor, with what turning a rect takes. */
export interface Screen {
    /** Where it is on the stage. */
    rect: Rect;
    /** How many of the stage's pixels one of the app's is on it. */
    unit: number;
}

/**
 * How many of the stage's pixels one of the app's is, on a monitor whose windows draw at
 * `windows` and whose pictures have `pictures` pixels for each of the stage's: 1 in the
 * logical layout, where the two are the same number, and the scale itself in the other, which
 * has only whole ones.
 */
export function unitOf(windows: number, pictures: number): number {
    const unit = Math.round(windows / pictures);
    return Number.isFinite(unit) ? Math.max(1, unit) : 1;
}

/** A rect of the stage's in the app's pixels. */
export function toApp(rect: Rect, screens: readonly Screen[]): Rect {
    const on = screenUnder(rect, screens);
    return on === null || on.unit === 1 ? rect : stretched(rect, on.rect, 1 / on.unit);
}

/** A rect of the app's on the stage. */
export function toStage(rect: Rect, screens: readonly Screen[]): Rect {
    const on = under(rect, screens, appRect);
    return on === null || on.unit === 1 ? rect : stretched(rect, on.rect, on.unit);
}

/**
 * A window's rect in the app's pixels, all of it by `drawnFor`, the monitor the compositor draws
 * it for. That is the one it is on (`monitorOfWindow`), which need not be the one its corner is
 * on: by that one, a pin that reached over onto a monitor at 200 % was told as if it were there,
 * and the next zoom took it there (D226).
 */
export function windowToApp(
    rect: Rect,
    screens: readonly Screen[],
    drawnFor: Screen | undefined,
): Rect {
    return toApp(rect, drawnFor === undefined ? screens : [drawnFor]);
}

/** The way back from `windowToApp`. */
export function windowToStage(
    rect: Rect,
    screens: readonly Screen[],
    drawnFor: Screen | undefined,
): Rect {
    return toStage(rect, drawnFor === undefined ? screens : [drawnFor]);
}

/**
 * Which monitor Mutter counts a window to be on: the one under its middle, and only if there is
 * none there, the one with most of it. `null` is for one that is on none, which Mutter counts to
 * the primary one's (`meta_monitor_manager_get_logical_monitor_from_rect`, the same in 46 to 50).
 */
export function monitorOfWindow(rect: Rect, monitors: readonly Rect[]): number | null {
    const x = rect.x + Math.trunc(rect.width / 2);
    const y = rect.y + Math.trunc(rect.height / 2);
    const middle = monitors.findIndex(
        m => x >= m.x && x < m.x + m.width && y >= m.y && y < m.y + m.height);
    return middle >= 0 ? middle : dominantMonitor(rect, monitors);
}

/** The monitor a window of the app's is meant for that is to be at `rect`, in the app's pixels. */
export function screenForWindow<S extends Screen>(rect: Rect, screens: readonly S[]): S | undefined {
    return screens[monitorOfWindow(rect, screens.map(appRect)) ?? -1];
}

/**
 * What takes a window to `at` on the stage, as large as it is on the monitor `on`, and leaves it on
 * that one: the place, and the monitor with it if the place alone is another one's.
 *
 * Mutter goes by the middle of a window. Where that is over another monitor, it still leaves it on
 * the one it comes from until its middle is over the other at the size it has there, too. If it is,
 * the window would be the other one's, and half or twice as large. Then it goes wholly onto its own.
 */
export function spotOn(at: Rect, on: number, screens: readonly Screen[]): { at: Rect; on?: number } {
    const rects = screens.map(({ rect }) => rect);
    const under = monitorOfWindow(at, rects);
    const own = screens[on];
    const other = screens[under ?? -1];
    if (own === undefined || other === undefined || own.unit === other.unit) return { at };
    const factor = other.unit / own.unit;
    const there = { ...at, width: at.width * factor, height: at.height * factor };
    if (monitorOfWindow(there, rects) !== under) return { at, on };
    const { x, y, width, height } = own.rect;
    return {
        at: {
            ...at,
            x: Math.max(x, Math.min(at.x, x + width - at.width)),
            y: Math.max(y, Math.min(at.y, y + height - at.height)),
        },
    };
}

/** How many of the stage's pixels one of the app's is under a rect of the stage's. */
export function unitUnder(rect: Rect, screens: readonly Screen[]): number {
    return screenUnder(rect, screens)?.unit ?? 1;
}

/** The monitor a rect of the stage's is turned by: see `under`. */
function screenUnder(rect: Rect, screens: readonly Screen[]): Screen | null {
    return under(rect, screens, screen => screen.rect);
}

/** A monitor in the app's pixels. */
function appRect({ rect, unit }: Screen): Rect {
    return { x: rect.x, y: rect.y, width: rect.width / unit, height: rect.height / unit };
}

/**
 * The monitor holding a rect's top left corner, which is the point that stays in place when
 * the rect is turned. One that starts off every monitor goes by the monitor nearest to that
 * corner: a pin the user has pushed over the left edge is still that monitor's.
 */
function under(
    rect: Rect,
    screens: readonly Screen[],
    boundsOf: (screen: Screen) => Rect,
): Screen | null {
    let best: Screen | null = null;
    let nearest = Infinity;
    for (const screen of screens) {
        const b = boundsOf(screen);
        const across = Math.max(b.x - rect.x, 0, rect.x - (b.x + b.width - 1));
        const down = Math.max(b.y - rect.y, 0, rect.y - (b.y + b.height - 1));
        const away = Math.hypot(across, down);
        if (away < nearest) {
            nearest = away;
            best = screen;
        }
    }
    return best;
}

/** `rect` made `factor` times as large, from a corner that stays where it is. */
function stretched(rect: Rect, corner: { x: number; y: number }, factor: number): Rect {
    return {
        x: corner.x + Math.round((rect.x - corner.x) * factor),
        y: corner.y + Math.round((rect.y - corner.y) * factor),
        width: Math.round(rect.width * factor),
        height: Math.round(rect.height * factor),
    };
}
