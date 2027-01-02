// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * Who a window belongs to on its way: the app, the user who has it in hand, or Mutter, which takes
 * it back with Esc and closes it. `Landings` with a stand-in for Mutter that only writes down what
 * it is asked for. Three monitors in the layout where the stage has their pixels: a large one at
 * 200 %, and two at 100 % on its right (D226, D231).
 */

import { beforeEach, describe, expect, it, vi } from 'vitest';

import type { Rect } from './place.js';

const ESC = 9;
const key = (symbol: number) => ({ type: () => 1, get_key_symbol: () => symbol });
const world = vi.hoisted(() => ({
    grabs: new Map<string, (display: unknown, window: unknown) => void>(),
    laters: [] as (() => void)[],
    windows: [] as unknown[],
    grabbed: false,
    event: null as { type: () => number; get_key_symbol: () => number } | null,
}));

vi.mock('gi://Clutter', () => ({
    default: { EventType: { KEY_PRESS: 1 }, KEY_Escape: 9, AnimationMode: {}, get_current_event: () => world.event },
}));
vi.mock('gi://GLib', () => ({
    default: { SOURCE_REMOVE: false, PRIORITY_DEFAULT: 0, timeout_add: () => 1, source_remove: () => {}, get_monotonic_time: () => 0 },
}));
vi.mock('gi://Meta', () => ({ default: { LaterType: { BEFORE_REDRAW: 0 } } }));
vi.mock('./capture.js', () => ({
    allMonitors: () => [
        { rect: { x: 0, y: 0, width: 3840, height: 2160 }, unit: 2 },
        { rect: { x: 3840, y: 0, width: 1920, height: 1080 }, unit: 1 },
        { rect: { x: 5760, y: 0, width: 1920, height: 1080 }, unit: 1 },
    ],
}));
vi.mock('./cards.js', () => ({
    isAlive: (window: Window | null) => window !== null && !window.closed,
    isAppWindow: () => true,
    isAskedFor: (window: Window) => window.askedFor,
}));

const { Landings } = await import('./landing.js');

const at = (x: number, y: number, width: number, height: number): Rect => ({ x, y, width, height });

/** A window as Mutter has it: `frame` is what it counts with, `drawn` how large the picture is. */
class Window {
    closed = false;
    /** An editor, say, and no card, pin or pill. */
    askedFor = false;
    /** What was asked of Mutter for it. */
    asked: string[] = [];
    drawn: Rect;
    #handlers: { signal: string; then: () => void }[] = [];

    constructor(public frame: Rect, public monitor: number) {
        this.drawn = { ...frame };
        world.windows.push(this);
    }

    #touched(what: string): void {
        if (this.closed) throw new Error(`${what} of a window Mutter has let go of takes the session down (D49)`);
    }
    get_frame_rect = (): Rect => (this.#touched('the frame'), { ...this.frame });
    get_buffer_rect = (): Rect => (this.#touched('the picture'), { ...this.drawn });
    get_monitor = (): number => (this.#touched('the monitor'), this.monitor);
    get_compositor_private = (): object => ({ set_position() {}, remove_transition() {}, ease() {} });
    connect = (signal: string, then: () => void): number => this.#handlers.push({ signal, then });
    disconnect = (id: number): void => void (this.#handlers[id - 1]!.then = () => {});
    move_frame = (_user: boolean, x: number, y: number): void => {
        this.#touched('a move');
        this.asked.push(`${x},${y}`);
        Object.assign(this.frame, { x, y });
        Object.assign(this.drawn, { x, y });
    };
    move_resize_frame = (_user: boolean, x: number, y: number, width: number, height: number): void => {
        this.#touched('a move');
        this.asked.push(`${x},${y} ${width}x${height}`);
    };

    says(what: string): void {
        for (const { signal, then } of [...this.#handlers]) if (signal === what) then();
    }

    /** The app has answered for its size, on the monitor it was asked for. */
    answers(frame: Rect, monitor: number): void {
        this.frame = { ...frame };
        this.drawn = { ...frame };
        this.monitor = monitor;
        this.says('size-changed');
        for (const later of world.laters.splice(0)) later();
    }
    /** An answer takes it there, to what it was asked or to what Mutter did with a key. */
    isTakenTo(place: Rect, monitor: number): void {
        this.isDraggedTo(place, monitor);
        this.says('position-changed');
        for (const later of world.laters.splice(0)) later();
    }
    /** The user sends it there with a key of GNOME's, which is over by the next frame. */
    isSentTo(place: Rect, monitor: number): void {
        world.laters.unshift(() => void (world.event = null));
        world.event = key(0);
        this.isTakenTo(place, monitor);
    }
    /** The user has dragged it there, where it is drawn for that monitor and counted for the other. */
    isDraggedTo(place: Rect, monitor: number): void {
        Object.assign(this.frame, { x: place.x, y: place.y });
        this.drawn = { ...place };
        this.monitor = monitor;
    }
}

const begin = (window: Window): void => {
    world.grabbed = true;
    world.grabs.get('grab-op-begin')!(null, window);
};
const end = (window: Window, event: typeof world.event = null): void => {
    world.grabbed = false;
    world.event = event;
    world.grabs.get('grab-op-end')!(null, window);
    world.event = null;
};
const landed = () => {
    const places: Rect[] = [];
    return { places, landed: (place: Rect) => void places.push(place), gone: () => {}, stopped: () => {} };
};
const goal = (place: Rect, unit: number) =>
    ({ at: place, own: { width: place.width / unit, height: place.height / unit }, slideMs: 0 });

let landings: InstanceType<typeof Landings>;
beforeEach(() => {
    Object.assign(world, { laters: [], windows: [], grabbed: false, event: null });
    world.grabs.clear();
    vi.stubGlobal('global', {
        display: {
            connect: (signal: string, then: (display: unknown, window: unknown) => void) => (world.grabs.set(signal, then), 1),
            disconnect: () => {},
            is_grabbed: () => world.grabbed,
        },
        compositor: { get_laters: () => ({ add: (_when: number, later: () => void) => world.laters.push(later) }) },
        get_window_actors: () => [],
    });
    landings = new Landings();
});

/** A card of 240x160 that the app has sent from the right monitor to the one at 200 %. */
function onItsWay(): Window {
    const window = new Window(at(4300, 300, 240, 160), 1);
    landings.place(window as never, goal(at(1000, 400, 480, 320), 2), landed());
    return window;
}

describe('a window in the user’s hand', () => {
    it('stays there when the app places it, and the app hears where that is', () => {
        const window = new Window(at(4300, 300, 240, 160), 1);
        begin(window);
        const ends = landed();
        landings.place(window as never, goal(at(4000, 900, 240, 160), 1), ends);
        landings.place(window as never, goal(at(1000, 400, 480, 320), 2), ends);
        expect(window.asked).toEqual([]);
        expect(ends.places).toEqual([at(4300, 300, 240, 160), at(4300, 300, 240, 160)]);
        end(window);
        landings.place(window as never, goal(at(4000, 900, 240, 160), 1), ends);
        expect(window.asked).toEqual(['4000,900']);
    });

    it('can close there', () => {
        const window = onItsWay();
        begin(window);
        window.closed = true;
        expect(() => end(window)).not.toThrow();
    });

    it('is asked for the size it has where it is let go', () => {
        const window = onItsWay();
        window.answers(at(1000, 400, 480, 320), 0);
        begin(window);
        window.isDraggedTo(at(4500, 500, 240, 160), 1);
        window.asked = [];
        end(window);
        expect(window.asked).toEqual(['4500,500 240x160']);
    });

    // More than half over the edge, which Mutter does not count until it holds at both sizes.
    it('is on the monitor Mutter has it on, and not on the one its middle is on', () => {
        const window = onItsWay();
        window.answers(at(1000, 400, 480, 320), 0);
        landings.place(window as never, goal(at(4300, 300, 240, 160), 1), landed());
        window.answers(at(4300, 300, 240, 160), 1);
        begin(window);
        window.isDraggedTo(at(3700, 300, 240, 160), 1);
        window.asked = [];
        end(window);
        expect(window.asked).toEqual([]);
        expect(landings.monitorOf(window as never)).toBe(1);
    });
});

describe('a pin that lies mostly over another monitor than its own', () => {
    // Shown with the pointer on the third, which has the scale of its own: it stayed counted to that.
    it('is taken to its own first, also from one of the same scale', () => {
        const window = new Window(at(6000, 300, 240, 160), 2);
        landings.place(window as never, { ...goal(at(3700, 300, 240, 160), 1), on: 1 }, landed());
        expect(window.asked[0]).toBe('3840,300');
        expect(window.asked.at(-1)).toBe('3700,300 240x160');
    });
});

describe('a key of the user\'s', () => {
    // Placed on the one monitor, then on the other, and Super+Shift+arrow: that is where it was asked
    // to be before, and the answer to that can still have been on its way.
    it('sends the window where the app has just had it', () => {
        const window = onItsWay();
        window.answers(at(1000, 400, 480, 320), 0);
        landings.place(window as never, goal(at(4300, 300, 240, 160), 1), landed());
        landings.place(window as never, goal(at(1000, 400, 480, 320), 2), landed());
        window.answers(at(1000, 400, 480, 320), 0);
        window.isSentTo(at(4300, 200, 240, 160), 1);
        expect(window.asked.at(-1)).toBe('4300,200 240x160');
        expect(landings.monitorOf(window as never)).toBe(1);
    });

    it('sends it there before it has got to its place, and an answer does not take it back', () => {
        const window = new Window(at(4300, 300, 240, 160), 1);
        const ends = landed();
        landings.place(window as never, goal(at(1000, 400, 480, 320), 2), ends);
        window.isSentTo(at(4300, 200, 240, 160), 1);
        expect(ends.places).toEqual([at(4300, 200, 240, 160)]);
        window.answers(at(1000, 400, 480, 320), 0);
        expect(window.asked.at(-1)).toBe('4300,200');
    });
});

describe('a key that Mutter asks the app about first, as on 49 and 50', () => {
    // There and back and there again: the third was taken for an answer, and back.
    it('is told from an answer once the older ones have come', () => {
        const window = onItsWay();
        window.answers(at(1000, 400, 480, 320), 0);
        window.isTakenTo(at(4300, 200, 240, 160), 1);
        window.answers(at(4300, 200, 240, 160), 1);
        window.asked = [];
        window.isTakenTo(at(900, 400, 480, 320), 0);
        window.answers(at(900, 400, 480, 320), 0);
        expect(window.asked.filter(what => !what.startsWith('900,400'))).toEqual([]);
        expect(landings.monitorOf(window as never)).toBe(0);
    });

    it('is told from one before the window has got to its place as well', () => {
        const window = new Window(at(4300, 300, 240, 160), 1);
        const ends = landed();
        landings.place(window as never, goal(at(1000, 400, 480, 320), 2), ends);
        window.isTakenTo(at(4300, 200, 240, 160), 1);
        expect(ends.places).toEqual([at(4300, 200, 240, 160)]);
    });

    // Zoomed and sent over, and back before the app had answered. It draws its new size unasked,
    // which looks like the answer to the second; the one to the first comes after that.
    it('is not told from one too soon after another size of the app\'s', () => {
        const window = new Window(at(0, 64, 576, 1000), 0);
        landings.place(window as never, goal(at(5000, 300, 144, 250), 1), landed());
        landings.place(window as never, goal(at(1010, 64, 288, 500), 2), landed());
        window.answers(at(1010, 64, 288, 500), 0);
        window.asked = [];
        window.isTakenTo(at(5000, 300, 144, 250), 1);
        expect(window.asked.at(-1)).toBe('1010,64 288x500');
    });
});

describe('Esc in a drag', () => {
    const esc = key(ESC);

    it('takes the window back to the monitor it came from', () => {
        const window = onItsWay();
        window.answers(at(1000, 400, 480, 320), 0);
        begin(window);
        window.isDraggedTo(at(4500, 500, 240, 160), 1);
        window.asked = [];
        end(window, esc);
        expect(window.asked.at(-1)).toBe('1000,400 480x320');
    });

    /** One that has long been where it is, which nobody looks after. */
    const atRest = (): Window => new Window(at(1000, 400, 480, 320), 0);

    // Mutter does not: it asks for the size the window had as well, which is none it may have there,
    // and then leaves it where it is. 46 and 47 count it at its size there by then, 48 to 50 may not.
    it.each([
        ['counted at the size it has there', 240, 160],
        ['counted at the size it had', 480, 320],
    ])('takes one back that was at rest, %s', (_what, width, height) => {
        const window = atRest();
        begin(window);
        window.isDraggedTo(at(4500, 500, 240, 160), 1);
        Object.assign(window.frame, { width, height });
        end(window, esc);
        expect(window.asked.at(-1)).toBe('1000,400 480x320');
    });

    // And asks it to be where it was let go. On its own monitor it is as large there as it is counted
    // at once, with nothing to answer for, and that is what is answered then. Its own move is made in
    // the middle of the key, and is not the user's.
    it('holds when what Mutter asked for is answered after it', () => {
        const window = atRest();
        begin(window);
        window.isDraggedTo(at(4500, 500, 240, 160), 1);
        window.move_frame = (_user, x, y) => {
            Object.assign(window, { frame: at(x, y, 480, 320), drawn: at(x, y, 480, 320), monitor: 0 });
            window.says('position-changed');
        };
        end(window, esc);
        expect(landings.placeOf(window as never)).toEqual(at(1000, 400, 480, 320));
        window.isTakenTo(at(4500, 500, 240, 160), 1);
        expect(window.asked.at(-1)).toBe('1000,400 480x320');
        expect(window.monitor).toBe(0);
    });

    it('does not keep the user from sending it over after that', () => {
        const window = atRest();
        begin(window);
        window.isDraggedTo(at(4500, 500, 240, 160), 1);
        end(window, esc);
        window.answers(at(1000, 400, 480, 320), 0);
        window.isSentTo(at(4300, 200, 240, 160), 1);
        window.answers(at(4300, 200, 240, 160), 1);
        expect(window.asked.at(-1)).toBe('4300,200 240x160');
        expect(landings.monitorOf(window as never)).toBe(1);
    });

    // After a zoom 49 and 50 ask the app about a key's size first, and it is moved with the answer.
    it('does not keep the user from it after a zoom either', () => {
        const window = atRest();
        begin(window);
        window.isDraggedTo(at(4500, 500, 240, 160), 1);
        end(window, esc);
        window.answers(at(1000, 400, 480, 320), 0);
        landings.place(window as never, goal(at(1000, 400, 528, 352), 2), landed());
        window.answers(at(1000, 400, 528, 352), 0);
        window.isTakenTo(at(4300, 200, 264, 176), 1);
        expect(window.asked.at(-1)).toBe('4300,200 264x176');
        expect(landings.monitorOf(window as never)).toBe(1);
    });

    // Mutter tiles it again, and restores it where it was let go: for three seconds it could not, and
    // stayed as large as it had been tiled.
    it('is Mutter\'s alone for a window that is not the app\'s to place', () => {
        const editor = new Window(at(3840, 0, 960, 1080), 1);
        editor.askedFor = true;
        begin(editor);
        editor.isDraggedTo(at(6200, 300, 900, 600), 2);
        end(editor, esc);
        editor.answers(at(3840, 0, 960, 1080), 1);
        editor.answers(at(6200, 300, 900, 600), 2);
        expect(editor.asked).toEqual([]);
    });

    it('is Mutter\'s alone on the monitor the window came from', () => {
        const window = atRest();
        begin(window);
        window.isDraggedTo(at(1400, 900, 480, 320), 0);
        end(window, esc);
        expect(window.asked).toEqual([]);
    });

    it('is only Esc, and only of the window that was in hand', () => {
        const [window, other] = [atRest(), atRest()];
        begin(window);
        window.isDraggedTo(at(4500, 500, 240, 160), 1);
        other.isDraggedTo(at(4500, 500, 240, 160), 1);
        end(other, esc);
        expect(other.asked).toEqual([]);
        begin(window);
        end(window);
        expect(window.asked).toEqual([]);
    });
});
