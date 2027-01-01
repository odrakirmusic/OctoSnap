// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from 'vitest';
import { type Cursor, cursorIn } from './cursors.js';

/**
 * The lists as each release's own introspection prints them (`Meta-14` to `Meta-17`, and
 * `Clutter-18`), the numbers counting from 0. 51 has 50's.
 */
const OLD = 'NONE DEFAULT NORTH_RESIZE SOUTH_RESIZE WEST_RESIZE EAST_RESIZE SE_RESIZE SW_RESIZE ' +
    'NE_RESIZE NW_RESIZE MOVE_OR_RESIZE_WINDOW BUSY DND_IN_DRAG DND_MOVE DND_COPY ' +
    'DND_UNSUPPORTED_TARGET POINTING_HAND CROSSHAIR IBEAM BLANK LAST';
const NEW = 'NONE DEFAULT CONTEXT_MENU HELP POINTER PROGRESS WAIT CELL CROSSHAIR TEXT VERTICAL_TEXT ' +
    'ALIAS COPY MOVE NO_DROP NOT_ALLOWED GRAB GRABBING E_RESIZE N_RESIZE NE_RESIZE NW_RESIZE ' +
    'S_RESIZE SE_RESIZE SW_RESIZE W_RESIZE EW_RESIZE NS_RESIZE NESW_RESIZE NWSE_RESIZE ' +
    'COL_RESIZE ROW_RESIZE ALL_SCROLL ZOOM_IN ZOOM_OUT DND_ASK ALL_RESIZE';
const list = (names: string): Record<string, number> =>
    Object.fromEntries(names.split(' ').map((name, value) => [name, value]));

const RELEASES: Record<string, Record<string, number>> = {
    '46': list(OLD),
    '47': list(OLD),
    '48': list(`INVALID ${NEW}`),
    '49': list(`INVALID ${NEW}`),
    '50': list(`INHERIT ${NEW}`),
};
const CURSORS: Cursor[] = ['default', 'crosshair', 'move', 'ns-resize', 'ew-resize', 'nwse-resize', 'nesw-resize'];

describe('the cursors of each GNOME Shell', () => {
    for (const [release, names] of Object.entries(RELEASES)) {
        it(`has every one the extension shows on ${release}, and no two alike`, () => {
            const found = CURSORS.map(cursor => cursorIn(names, cursor));
            expect(found.every(value => value !== null && value > 0)).toBe(true);
            expect(new Set(found).size).toBe(CURSORS.length);
        });
    }

    it('takes the two-headed arrows where there are any', () => {
        expect(cursorIn(RELEASES['48'], 'ns-resize')).toBe(RELEASES['48']!['NS_RESIZE']);
        expect(cursorIn(RELEASES['46'], 'ns-resize')).toBe(RELEASES['46']!['NORTH_RESIZE']);
        expect(cursorIn(RELEASES['49'], 'move')).toBe(RELEASES['49']!['MOVE']);
        expect(cursorIn(RELEASES['47'], 'move')).toBe(RELEASES['47']!['MOVE_OR_RESIZE_WINDOW']);
    });

    it('shows the default for one a later release has renamed again, and never an invalid one', () => {
        expect(cursorIn({ INVALID: 0, DEFAULT: 2 }, 'move')).toBe(2);
        expect(cursorIn({ INVALID: 0, MOVE: 0 }, 'move')).toBeNull();
        expect(cursorIn({}, 'move')).toBeNull();
        expect(cursorIn(undefined, 'default')).toBeNull();
    });
});
