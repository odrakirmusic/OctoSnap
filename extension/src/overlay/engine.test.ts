// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * The overlay driven press by press, with a stand-in for everything of the shell's. What a single
 * step comes to is `selection.test.ts`'s; here it is what one gesture leaves for the next:
 * a move and back, Space in the middle of a drag, Shift and then a typed size (D229).
 */

import { beforeEach, describe, expect, it, vi } from 'vitest';

import type { Rect } from './selection.js';

interface Monitor extends Rect {
    scale?: number;
    unit?: number;
}
interface ToolbarHandlers {
    sizeTyped(w: number | null, h: number | null): void;
    lockChanged(locked: boolean): void;
    ratioChosen(ratio: number | null): void;
}

const world = vi.hoisted(() => ({
    monitors: [] as Monitor[],
    pointer: [0, 0] as [number, number],
    /** What the overlay shows selected, as its monitors were last told. */
    selection: undefined as Rect | null | undefined,
    onEvent: null as ((actor: unknown, event: unknown) => boolean) | null,
    toolbar: null as ToolbarHandlers | null,
    /** What the overlay asked to hear of the monitors, while it asks. */
    monitorsChange: null as (() => void) | null,
    /** Let go of when a frozen frame is asked for, which is then waited for. */
    frozen: null as Promise<void> | null,
    /** What the overlay has said for the log. */
    said: [] as string[],
}));

const TYPES = vi.hoisted(() => ({ BUTTON_PRESS: 1, MOTION: 2, BUTTON_RELEASE: 3, KEY_PRESS: 4, KEY_RELEASE: 5, TOUCH_BEGIN: 6 }));

vi.mock('gi://Clutter', () => ({
    default: {
        EventType: TYPES,
        EVENT_PROPAGATE: false,
        EVENT_STOP: true,
        BUTTON_PRIMARY: 1,
        ModifierType: { SHIFT_MASK: 1, CONTROL_MASK: 4, MOD1_MASK: 8 },
        ...Object.fromEntries(
            ['Escape', 'Return', 'KP_Enter', 'Tab', 'ISO_Left_Tab', 'Control_L', 'Control_R', 'space',
                'Left', 'Right', 'Up', 'Down', 'KP_Left', 'KP_Right', 'KP_Up', 'KP_Down'].map(name => [`KEY_${name}`, name]),
        ),
    },
}));
vi.mock('gi://GLib', () => ({ default: { get_monotonic_time: () => 0 } }));
vi.mock('gi://St', () => ({ default: {} }));
vi.mock('gi://Shell', () => ({ default: { ActionMode: {} } }));
vi.mock('resource:///org/gnome/shell/ui/main.js', () => ({ pushModal: () => ({}), popModal: () => {} }));
vi.mock('../capture.js', () => ({
    freezeScreen: async () => {
        await world.frozen;
        return { content: {} };
    },
    viewRates: () => [],
}));
vi.mock('../later.js', () => ({ afterNextPaint: () => {}, waitForRedraw: async () => {} }));
vi.mock('../units.js', () => ({ interfaceScale: () => 1 }));
vi.mock('../appDefaults.js', () => ({ readGifDefaults: () => ({}) }));
vi.mock('../log.js', () => ({
    info: (line: string) => {
        world.said.push(line);
    },
    error: () => {},
}));
vi.mock('../pets/events.js', () => ({ tellPets: () => {} }));
vi.mock('../shellCompat.js', () => ({ setCursor: () => {} }));
vi.mock('./aside.js', () => ({ CardsAside: class { any = false; restore(): void {} } }));
vi.mock('./encodeAhead.js', () => ({ EncodeAhead: class { consider(): void {} drop(): void {} } }));
vi.mock('./magnifier.js', () => ({ Crosshair: class {} }));
vi.mock('./motion.js', () => ({ OVERLAY_OPEN: {}, OVERLAY_CANCEL: {}, fadeIn: () => {}, fadeOutAndDrop: () => {}, settle: () => {} }));
vi.mock('./host.js', () => ({
    createOverlayHost: () => ({
        connect(name: string, run: typeof world.onEvent): void {
            if (name === 'event') world.onEvent = run;
        },
        add_child(): void {},
        grab_key_focus(): void {},
        destroy(): void {},
    }),
    untilMonitorsChange: (changed: () => void) => {
        world.monitorsChange = changed;
        return () => {
            world.monitorsChange = null;
        };
    },
}));
vi.mock('./root.js', () => ({
    monitorGeometries: () => world.monitors.map((m, index) => ({ scale: 1, unit: 1, ...m, index })),
    OverlayRoot: class {
        actor = {};
        constructor(readonly monitor: Monitor) {}
        setBackdrop(): void {}
        setBackdropVisible(): void {}
        setHint(): void {}
        setAccent(): void {}
        hideChrome(): void {}
        destroy(): void {}
        setSelection(rect: Rect | null): void {
            world.selection = rect === null ? null : { ...rect };
        }
    },
}));
vi.mock('./toolbar.js', () => ({
    TOOLBAR_MODES: [{ id: 'area', ready: true }],
    Toolbar: class {
        editing = false;
        constructor(_host: unknown, _monitor: unknown, readonly scale: number, _mode: unknown, _gif: unknown, _rates: unknown, handlers: ToolbarHandlers) {
            world.toolbar = handlers;
        }
        setFieldsFocusable(): void {}
        setActiveMode(): void {}
        update(): void {}
        destroy(): void {}
        containsStagePoint(): boolean { return false; }
        dismissPopupsOutside(): boolean { return false; }
    },
}));

const { AreaOverlay } = await import('./engine.js');

const SHIFT = 1;
const CTRL = 4;
const ALT = 8;
const at = (x: number, y: number, width: number, height: number): Rect => ({ x, y, width, height });

/** A hand on the overlay. Each step answers with what is selected after it. */
function open(monitors: Monitor[], options: { allInOne?: boolean; initialRect?: Rect } = {}) {
    world.monitors = monitors;
    world.selection = undefined;
    world.toolbar = null;
    vi.stubGlobal('global', {
        stage: { width: 9999, height: 9999 },
        get_pointer: () => [...world.pointer, 0],
    });
    world.pointer = [monitors[0]!.x + 1, monitors[0]!.y + 1];
    void new AreaOverlay().open({ crosshair: 'off', magnifier: false, ...options });
    const send = (type: number, x: number, y: number, state: number, key = ''): Rect | null | undefined => {
        world.pointer = [x, y];
        world.onEvent!(null, {
            type: () => type,
            get_coords: () => [x, y],
            get_state: () => state,
            get_button: () => 1,
            get_key_symbol: () => key,
        });
        return world.selection;
    };
    return {
        press: (x: number, y: number, state = 0) => send(TYPES.BUTTON_PRESS, x, y, state),
        move: (x: number, y: number, state = 0) => send(TYPES.MOTION, x, y, state),
        release: (x: number, y: number, state = 0) => send(TYPES.BUTTON_RELEASE, x, y, state),
        key: (key: string, state = 0) => send(TYPES.KEY_PRESS, ...world.pointer, state, key),
        keyUp: (key: string, state = 0) => send(TYPES.KEY_RELEASE, ...world.pointer, state, key),
        drag(x: number, y: number, toX: number, toY: number, state = 0) {
            this.press(x, y, state);
            this.move(toX, toY, state);
            return this.release(toX, toY, state);
        },
    };
}

const LAPTOP = [at(0, 0, 1920, 1080)];
/** A monitor with a smaller one on its left. */
const SMALL_LEFT = [at(0, 0, 2560, 1440), at(-1280, 0, 1280, 720)];

beforeEach(() => vi.unstubAllGlobals());

describe('a selection that is moved', () => {
    it('stays on the screen when it is pushed past an edge', () => {
        const hand = open(LAPTOP);
        hand.press(500, 500);
        hand.move(600, 550);
        hand.key('space');
        expect(hand.move(1, 550)).toEqual(at(0, 500, 100, 50));
        expect(hand.move(0, 550)).toEqual(at(0, 500, 100, 50));
        expect(hand.move(0, 0)).toEqual(at(0, 0, 100, 50));
    });

    it('stays there by the keyboard too', () => {
        const hand = open(LAPTOP, { allInOne: true, initialRect: at(0, 300, 8, 400) });
        expect(hand.key('Left', SHIFT)).toEqual(at(0, 300, 8, 400));
    });

    it('has its size again once it is back from a smaller monitor', () => {
        const hand = open(SMALL_LEFT, { allInOne: true, initialRect: at(100, 100, 1900, 1000) });
        hand.press(1900, 600);
        expect(hand.move(-600, 600)).toEqual(at(-1280, 0, 1280, 720));
        expect(hand.move(-800, 600)).toEqual(at(-1280, 0, 1280, 720));
        expect(hand.move(1900, 600)).toEqual(at(100, 100, 1900, 1000));
    });

    it('keeps the ratio of the toolbar where it does not fit', () => {
        const hand = open([at(0, 0, 2560, 1440), at(2560, 0, 1536, 960)], { allInOne: true, initialRect: at(100, 100, 1920, 1080) });
        world.toolbar!.ratioChosen(16 / 9);
        hand.press(1000, 600);
        expect(hand.move(3400, 600)).toMatchObject({ width: 1536, height: 864 });
        expect(hand.release(1000, 600)).toMatchObject({ width: 1536, height: 864 });
    });
});

describe('Space in the middle of a drag', () => {
    it('goes on from the middle with Alt', () => {
        const hand = open(LAPTOP);
        hand.press(900, 500, ALT);
        expect(hand.move(1000, 560, ALT)).toEqual(at(800, 440, 200, 120));
        hand.key('space', ALT);
        expect(hand.move(1100, 560, ALT)).toEqual(at(900, 440, 200, 120));
        hand.keyUp('space', ALT);
        expect(hand.move(1100, 560, ALT)).toEqual(at(900, 440, 200, 120));
    });

    it('goes on from the corner the drag began at, whatever a ratio added', () => {
        const hand = open(LAPTOP);
        hand.press(200, 300, SHIFT);
        expect(hand.move(600, 350, SHIFT)).toEqual(at(200, 300, 400, 400));
        hand.key('space', SHIFT);
        expect(hand.move(650, 350, SHIFT)).toEqual(at(250, 300, 400, 400));
        hand.keyUp('space', SHIFT);
        expect(hand.move(700, 350, SHIFT)).toEqual(at(250, 300, 450, 450));
    });

    // The hand goes on where an edge stops the selection.
    it('goes on from there at an edge the corner it holds was carried to', () => {
        const hand = open(LAPTOP);
        hand.press(400, 600);
        hand.move(700, 300);
        hand.key('space');
        expect(hand.move(700, 1079)).toEqual(at(400, 780, 300, 300));
        hand.keyUp('space');
        expect(hand.move(700, 1079)).toEqual(at(400, 780, 300, 300));
        expect(hand.move(701, 1070)).toEqual(at(400, 770, 301, 310));
        // And so the next time.
        hand.key('space');
        expect(hand.move(1919, 1079)).toEqual(at(1619, 770, 301, 310));
        hand.keyUp('space');
        expect(hand.move(1919, 1079)).toEqual(at(1619, 770, 301, 310));
        expect(hand.move(1909, 1079)).toEqual(at(1619, 770, 290, 310));
    });

    it('is not taken for a click in the corner it was carried to', () => {
        const hand = open(LAPTOP, { allInOne: true });
        hand.press(400, 300);
        hand.move(700, 600);
        hand.key('space');
        expect(hand.move(0, 0)).toEqual(at(0, 0, 300, 300));
        hand.keyUp('space');
        expect(hand.release(0, 0)).toEqual(at(0, 0, 300, 300));
        // The next drag knows nothing of it.
        expect(hand.drag(800, 800, 900, 900)).toEqual(at(800, 800, 100, 100));
    });

    it('is one move however often the key repeats', () => {
        const hand = open(LAPTOP);
        hand.press(500, 500);
        hand.move(700, 600);
        for (let i = 0; i < 5; i++) hand.key('space');
        expect(hand.move(760, 640)).toEqual(at(560, 540, 200, 100));
        hand.key('space');
        expect(hand.move(700, 600)).toEqual(at(500, 500, 200, 100));
    });
});

describe('a ratio held with Shift', () => {
    it('is over with its drag', () => {
        const hand = open(LAPTOP, { allInOne: true });
        expect(hand.drag(100, 100, 500, 300, SHIFT)).toEqual(at(100, 100, 400, 400));
        world.toolbar!.sizeTyped(600, null);
        expect(world.selection).toEqual(at(100, 100, 600, 400));
        world.toolbar!.sizeTyped(null, 200);
        expect(world.selection).toEqual(at(100, 100, 600, 200));
    });

    it('is the one of the selection as Shift goes down again', () => {
        const hand = open(LAPTOP, { allInOne: true });
        hand.drag(100, 100, 500, 300, SHIFT);
        for (let i = 0; i < 20; i++) hand.key('Right', SHIFT | CTRL);
        expect(world.selection).toEqual(at(100, 100, 600, 400));
        hand.press(700, 500);
        expect(hand.move(790, 560, SHIFT)).toEqual(at(100, 100, 690, 460));
    });
});

describe('the ratio on the toolbar', () => {
    it('is what a selection comes to where it does not fit', () => {
        open(LAPTOP, { allInOne: true, initialRect: at(100, 200, 1600, 500) });
        world.toolbar!.ratioChosen(1);
        expect(world.selection).toEqual(at(100, 0, 1080, 1080));
    });

    it('holds for a typed size and for the keyboard', () => {
        const hand = open([at(0, 0, 1920, 1200)], { allInOne: true, initialRect: at(0, 0, 1600, 900) });
        world.toolbar!.ratioChosen(16 / 9);
        expect(hand.key('Right', CTRL | SHIFT)).toEqual(at(0, 0, 1610, 906));
        world.toolbar!.sizeTyped(5000, null);
        expect(world.selection).toEqual(at(0, 0, 1920, 1080));
    });
});

describe('the edge of the screen', () => {
    // The pointer goes no further than the last pixel.
    it('is reached by a drag from corner to corner', () => {
        const hand = open(LAPTOP, { allInOne: true });
        expect(hand.drag(0, 0, 1919, 1079)).toEqual(at(0, 0, 1920, 1080));
        hand.key('Escape');
        const other = open(LAPTOP, { allInOne: true });
        expect(other.drag(1919, 1079, 1000, 600)).toEqual(at(1000, 600, 920, 480));
    });

    it('is reached by a handle, wherever it was taken', () => {
        for (const [dx, dy] of [[0, 0], [6, 5], [-6, -5]] as const) {
            const hand = open(LAPTOP, { allInOne: true, initialRect: at(500, 300, 200, 200) });
            hand.press(700 + dx, 500 + dy);
            expect(hand.move(1919, 1079)).toEqual(at(500, 300, 1420, 780));
        }
    });

    it('takes nothing of a selection that is moved there', () => {
        const hand = open(LAPTOP, { allInOne: true, initialRect: at(1500, 300, 200, 200) });
        hand.press(1600, 400);
        expect(hand.move(1819, 400)).toEqual(at(1719, 300, 200, 200));
        expect(hand.move(1919, 400)).toEqual(at(1720, 300, 200, 200));
    });
});

describe('the last pixel of the screen', () => {
    const wide = (): ReturnType<typeof open> => open(LAPTOP, { allInOne: true, initialRect: at(500, 300, 400, 300) });

    it('is the edge in its last half too, where the pointer is rounded to past it', () => {
        for (const [x, y] of [[1919, 1079], [1919.6, 1079], [1919.6, 1079.7]] as const) {
            const hand = wide();
            hand.press(908, 608);
            expect(hand.move(x, y)).toEqual(at(500, 300, 1420, 780));
            expect(open(LAPTOP).drag(300, 200, x, y)).toEqual(at(300, 200, 1620, 880));
        }
    });

    it('makes no selection of a click that begins on it', () => {
        for (const to of [[1916, 501], [1916, 497], [1919, 500]] as const) {
            expect(open(LAPTOP, { allInOne: true }).drag(1919, 500, ...to)).toBeFalsy();
        }
        expect(open(LAPTOP, { allInOne: true }).drag(1919, 500, 1914, 501)).toEqual(at(1914, 500, 6, 1));
    });

    it('leaves a selection that Space carries there as large as it was', () => {
        const hand = open(LAPTOP);
        hand.press(100, 100);
        hand.move(500, 400);
        hand.key('space');
        expect(hand.move(1919, 1079)).toEqual(at(1520, 780, 400, 300));
        hand.keyUp('space');
        expect(hand.move(1919, 1079)).toEqual(at(1520, 780, 400, 300));
        // And one that was drawn to it, carried away.
        const other = open(LAPTOP);
        other.press(1000, 500);
        other.move(1919, 1079);
        other.key('space');
        other.move(1819, 979);
        other.keyUp('space');
        expect(other.move(1819, 979)).toEqual(at(899, 399, 920, 580));
    });

    it('moves no handle that was pressed on it before the hand has moved', () => {
        const hand = open(LAPTOP, { allInOne: true, initialRect: at(1300, 400, 612, 300) });
        hand.press(1919, 550);
        expect(hand.move(1919, 550)).toEqual(at(1300, 400, 612, 300));
        expect(hand.move(1918, 550)).toEqual(at(1300, 400, 611, 300));
        expect(hand.move(1919, 550)).toEqual(at(1300, 400, 620, 300));
    });

    it('nor when the hand only goes along the edge', () => {
        const hand = open(LAPTOP, { allInOne: true, initialRect: at(1300, 400, 612, 300) });
        hand.press(1919, 550);
        for (const y of [551, 549, 550]) expect(hand.move(1919, y)).toEqual(at(1300, 400, 612, 300));
        const corner = open(LAPTOP, { allInOne: true, initialRect: at(1300, 400, 612, 300) });
        corner.press(1919, 700);
        expect(corner.move(1919, 720)).toEqual(at(1300, 400, 612, 320));
    });
});

describe('the edge between two monitors', () => {
    const PAIR = [at(1920, 0, 1920, 1080), at(0, 0, 1920, 1080)];

    it('is passed by a handle as any other place', () => {
        const hand = open(PAIR, { allInOne: true, initialRect: at(500, 300, 400, 300) });
        hand.press(908, 450);
        const right = [1917, 1919, 1920, 1921].map(x => { const r = hand.move(x, 450)!; return r.x + r.width; });
        expect(right).toEqual([1909, 1911, 1912, 1913]);
    });

    it('leaves a drag with Alt on the one it was pressed on', () => {
        const hand = open(PAIR);
        hand.press(1919, 500, ALT);
        expect(hand.move(1800, 600, ALT)).toEqual(at(1800, 400, 120, 200));
        // Its first pixel has as much of the drag on the other one, whichever way it goes.
        for (const monitors of [PAIR, [PAIR[1]!, PAIR[0]!]]) {
            for (const to of [2040, 1800]) {
                const other = open(monitors);
                other.press(1920, 500, ALT);
                expect(other.move(to, 600, ALT)).toEqual(at(1920, 400, 120, 200));
            }
        }
    });
});

describe('a handle taken beside its middle', () => {
    it('moves by as much as the pointer', () => {
        const hand = open(LAPTOP, { allInOne: true, initialRect: at(500, 300, 400, 300) });
        hand.press(908, 609);
        expect(hand.move(908, 609)).toEqual(at(500, 300, 400, 300));
        expect(hand.move(909, 611)).toEqual(at(500, 300, 401, 302));
        hand.release(909, 611);
        hand.press(497, 450);
        expect(hand.move(487, 400)).toEqual(at(490, 300, 411, 302));
    });
});

describe('a selection made with the keyboard', () => {
    it('has the ratio of the toolbar', () => {
        const hand = open(LAPTOP, { allInOne: true });
        world.toolbar!.ratioChosen(1);
        expect(hand.key('Right')).toEqual(at(690, 270, 540, 540));
        expect(hand.key('Right', CTRL)).toMatchObject({ width: 541, height: 541 });
    });
});

describe('Shift where a selection has no width yet', () => {
    it('locks the ratio as soon as it has one', () => {
        const hand = open(LAPTOP);
        hand.press(500, 500);
        expect(hand.move(500, 560)).toEqual(at(500, 500, 0, 60));
        expect(hand.move(520, 600, SHIFT)).toEqual(at(500, 500, 20, 100));
        expect(hand.move(540, 620, SHIFT)).toEqual(at(500, 500, 40, 200));
    });
});

describe('a handle let go on the edge it holds', () => {
    it('clears the selection, and the next press draws a new one', () => {
        const hand = open(LAPTOP, { allInOne: true, initialRect: at(500, 300, 200, 200) });
        expect(hand.drag(700, 400, 500, 400)).toBeNull();
        expect(hand.drag(508, 392, 700, 700)).toEqual(at(508, 392, 192, 308));
    });
});

describe('any hand', () => {
    it('never leaves a selection off the monitors', () => {
        let seed = 5;
        const upTo = (n: number): number => {
            seed = (seed * 1103515245 + 12345) % 2147483648;
            return seed % n;
        };
        for (const [monitors, unit] of [[LAPTOP, 1], [SMALL_LEFT, 1], [[at(0, 0, 3000, 2000)], 3],
            [[at(0, 0, 3840, 2160), { ...at(3840, 540, 1920, 1080), unit: 1 }], 2]] as [Monitor[], number][]) {
            const set = monitors.map(m => ({ unit, ...m }));
            const left = Math.min(...set.map(m => m.x));
            const point = (): [number, number] => [left + upTo(5800), upTo(2200)];
            let hand = open(set, { allInOne: true });
            let steps: string[] = [];
            for (let i = 0; i < 6000; i++) {
                // A click inside confirms, and nothing moves after that.
                if (i % 30 === 0) {
                    hand = open(set, { allInOne: i % 60 === 0 });
                    steps = [];
                }
                const [x, y] = point();
                const state = [0, 0, SHIFT, ALT, SHIFT | ALT][upTo(5)]!;
                const step = upTo(12);
                steps.push([step, x, y, state].join());
                if (step < 2) hand.press(x, y, state);
                else if (step < 7) hand.move(x, y, state);
                else if (step === 7) hand.release(x, y, state);
                else if (step === 8) hand.key('space', state);
                else if (step === 9) hand.keyUp('space', state);
                else if (step === 10) hand.key(['Left', 'Right', 'Up', 'Down'][upTo(4)]!, [0, SHIFT, CTRL, CTRL | SHIFT][upTo(4)]!);
                else if (upTo(3) === 0) world.toolbar?.ratioChosen([null, 1, 16 / 9, 0.5][upTo(4)]!);
                else world.toolbar?.sizeTyped(1 + upTo(4000), null);
                const r = world.selection;
                if (r == null || r.width === 0 || r.height === 0) continue;
                const on = set.filter(m => r.x >= m.x && r.y >= m.y && r.x + r.width <= m.x + m.width && r.y + r.height <= m.y + m.height);
                expect(on.length, `${JSON.stringify(r)} after ${steps.slice(-6).join(' | ')}`).toBe(1);
            }
        }
    });
});

describe('the monitors changing under a selection (D234)', () => {
    /** An overlay and how it ends, with the hand's presses left to the test. */
    const begin = (options: { allInOne?: boolean; freeze?: boolean } = {}) => {
        world.monitors = LAPTOP;
        world.onEvent = null;
        world.monitorsChange = null;
        world.said = [];
        vi.stubGlobal('global', { stage: { width: 9999, height: 9999 }, get_pointer: () => [1, 1, 0] });
        const overlay = new AreaOverlay();
        return { overlay, ended: overlay.open({ crosshair: 'off', magnifier: false, ...options }) };
    };
    const event = (type: number, x: number, y: number) => ({
        type: () => type,
        get_coords: () => [x, y],
        get_state: () => 0,
        get_button: () => 1,
        get_key_symbol: () => '',
    });

    it('closes it, and nothing is taken', async () => {
        const { overlay, ended } = begin({ allInOne: true });
        world.onEvent!(null, event(TYPES.BUTTON_PRESS, 300, 200));
        world.onEvent!(null, event(TYPES.MOTION, 700, 500));
        world.onEvent!(null, event(TYPES.BUTTON_RELEASE, 700, 500));
        expect(world.selection).toEqual(at(300, 200, 400, 300));
        world.monitorsChange!();
        await expect(ended).resolves.toBeNull();
        expect(world.said.filter(line => line.includes('monitors changed'))).toHaveLength(1);
        overlay.destroy();
    });

    it('closes it in the middle of a drag too', async () => {
        const { overlay, ended } = begin();
        world.onEvent!(null, event(TYPES.BUTTON_PRESS, 300, 200));
        world.onEvent!(null, event(TYPES.MOTION, 500, 400));
        world.monitorsChange!();
        await expect(ended).resolves.toBeNull();
        overlay.destroy();
    });

    it('is not heard of once the overlay is gone', () => {
        const { overlay } = begin();
        expect(world.monitorsChange).not.toBeNull();
        overlay.destroy();
        expect(world.monitorsChange).toBeNull();
    });

    it('leaves a selection that was already made as it was', async () => {
        const { overlay, ended } = begin();
        world.onEvent!(null, event(TYPES.BUTTON_PRESS, 300, 200));
        world.onEvent!(null, event(TYPES.MOTION, 700, 500));
        world.onEvent!(null, event(TYPES.BUTTON_RELEASE, 700, 500));
        world.monitorsChange!();
        expect((await ended)?.rect).toEqual(at(300, 200, 400, 300));
        // Nor does it say that it closed, which the harnesses go by, or take itself down
        // before the flow has read the pixels.
        expect(world.said.filter(line => line.includes('monitors changed'))).toEqual([]);
        expect(world.monitorsChange).not.toBeNull();
        overlay.destroy();
    });

    it('opens nothing when it comes while the screen is being frozen', async () => {
        let thaw = (): void => {};
        world.frozen = new Promise(resolve => {
            thaw = resolve;
        });
        const { overlay, ended } = begin({ freeze: true });
        expect(world.monitorsChange).not.toBeNull();
        world.monitorsChange!();
        thaw();
        await expect(ended).resolves.toBeNull();
        // No host was made, so nothing was asked for its events.
        expect(world.onEvent).toBeNull();
        overlay.destroy();
        expect(world.monitorsChange).toBeNull();
        world.frozen = null;
    });
});
