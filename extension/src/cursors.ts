// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * What each GNOME Shell calls the cursors the extension shows (`shellCompat.ts`, D206, D228).
 *
 * There are three lists: `Meta.Cursor` of 46 and 47, another `Meta.Cursor` of 48 and 49, and
 * `Clutter.CursorType` of 50. A name that is not in a list is `undefined` in JavaScript, which
 * the display takes as its invalid cursor, and Mutter aborts when it comes to draw that one:
 * the session ends, with everything that was open in it. 0.1.17 had 46's names for 48 and 49
 * as well, and the pointer over a finished selection was enough.
 *
 * Imports nothing from `gi://`, to run under Node in the tests.
 */

/** The cursors the extension shows, by the name of what they are for. */
export type Cursor = 'default' | 'crosshair' | 'move' | 'ns-resize' | 'ew-resize' | 'nwse-resize' | 'nesw-resize';

/** The names of each, 48's and 50's first. */
const NAMES: Record<Cursor, readonly string[]> = {
    'default': ['DEFAULT'],
    'crosshair': ['CROSSHAIR'],
    'move': ['MOVE', 'MOVE_OR_RESIZE_WINDOW'],
    'ns-resize': ['NS_RESIZE', 'NORTH_RESIZE'],
    'ew-resize': ['EW_RESIZE', 'EAST_RESIZE'],
    'nwse-resize': ['NWSE_RESIZE', 'NW_RESIZE'],
    'nesw-resize': ['NESW_RESIZE', 'NE_RESIZE'],
};

/**
 * `cursor` in the running shell's own list, or its default if the list has no name of it, or
 * null if it has not even that: a cursor that is left as it is, rather than one that is not.
 */
export function cursorIn(list: Readonly<Record<string, unknown>> | undefined, cursor: Cursor): number | null {
    for (const name of [...NAMES[cursor], ...NAMES.default]) {
        const value = list?.[name];
        // 0 is 46's for no cursor at all and 48's for an invalid one.
        if (typeof value === 'number' && value !== 0) return value;
    }
    return null;
}
