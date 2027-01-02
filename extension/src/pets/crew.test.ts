// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { Settings } from '../settings.js';

/**
 * The crew and its pets as they are, on a stand-in shell: what is faked is what only draws
 * -- the sprites, the effects, the menu -- and the shell's own objects, with a clock and
 * timeouts the test runs by hand.
 */
const shell = vi.hoisted(() => {
    const timers = new Map<number, { at: number; run: () => boolean }>();
    const signals = new Map<string, () => void>();
    const state = { now: 1000, ids: 0, fullscreen: false, idle: null as (() => void) | null, active: null as (() => void) | null };

    /** An object whose signals the test can emit, by `name:signal`. */
    const emitter = <T extends object>(name: string, extra: T) => ({
        connect: (signal: string, callback: () => void) => {
            signals.set(`${name}:${signal}`, callback);
            return ++state.ids;
        },
        disconnect: () => {},
        ...extra,
    });

    const add = (ms: number, run: () => boolean) => {
        timers.set(++state.ids, { at: state.now + ms, run });
        return state.ids;
    };

    /** Lets `ms` pass, running each timeout as it falls due, and returns how many ran. */
    const pass = (ms: number) => {
        const end = state.now + ms;
        let ran = 0;
        for (;;) {
            const due = [...timers].filter(([, timer]) => timer.at <= end).sort((a, b) => a[1].at - b[1].at)[0];
            if (due === undefined) break;
            const [id, timer] = due;
            state.now = timer.at;
            ran++;
            if (!timer.run()) timers.delete(id);
        }
        state.now = end;
        return ran;
    };

    const monitor = { x: 0, y: 0, width: 1920, height: 1080 };
    const layout = emitter('layout', { monitors: [monitor], primaryIndex: 0, getWorkAreaForMonitor: () => monitor, modalDialogGroup: emitter('dialogs', { get_children: () => [] }) });

    Object.assign(globalThis, {
        stage: { width: 1920, height: 1080, get_children: () => [], grab: () => ({ dismiss: () => {} }) },
        get_pointer: () => [0, 0],
        display: emitter('display', { get_monitor_scale: () => 1, get_monitor_in_fullscreen: () => state.fullscreen }),
        workspace_manager: emitter('workspaces', { get_active_workspace: () => null }),
        backend: {
            get_core_idle_monitor: () => ({
                add_idle_watch: (_ms: number, callback: () => void) => {
                    state.idle = callback;
                    return ++state.ids;
                },
                add_user_active_watch: (callback: () => void) => {
                    state.active = callback;
                    return ++state.ids;
                },
                remove_watch: () => {},
            }),
            get_remote_access_controller: () => emitter('remote', {}),
        },
    });

    return { timers, signals, state, emitter, add, pass, layout };
});

vi.mock('gi://GLib', () => ({
    default: {
        PRIORITY_DEFAULT: 0,
        PRIORITY_LOW: 300,
        SOURCE_REMOVE: false,
        SOURCE_CONTINUE: true,
        get_monotonic_time: () => shell.state.now * 1000,
        random_int: () => 7,
        timeout_add: (_priority: number, ms: number, run: () => boolean) => shell.add(ms, run),
        timeout_add_seconds: (_priority: number, s: number, run: () => boolean) => shell.add(s * 1000, run),
        source_remove: (id: number) => shell.timers.delete(id),
    },
}));
vi.mock('gi://Clutter', () => ({
    default: {
        // The crew's layers, which only hold the actors.
        Actor: class {
            add_child() {}
        },
        FixedLayout: class {},
        AnimationMode: {},
        BUTTON_PRIMARY: 1,
        BUTTON_SECONDARY: 3,
        EVENT_STOP: true,
        EVENT_PROPAGATE: false,
    },
}));
vi.mock('gi://St', () => ({ default: { Settings: { get: () => shell.emitter('st', { enable_animations: true }) } } }));
vi.mock('resource:///org/gnome/shell/ui/main.js', () => ({
    layoutManager: shell.layout,
    overview: shell.emitter('overview', { visible: false }),
}));
vi.mock('../units.js', () => ({ pictureScale: () => 1, interfaceScale: () => 1 }));
vi.mock('../overlay/host.js', () => ({
    createOverlayHost: () => ({ connect: () => 0, add_child: () => {}, set_size: () => {}, destroy: () => {} }),
}));
vi.mock('./menu.js', () => ({ PetMenu: class {} }));
vi.mock('./effects.js', () => ({
    Effects: class {
        busy = false;
        emote() {}
        burst() {}
        fly() {}
        flyAway() {}
        hideAll() {}
        setFront() {}
        update() {}
        destroy() {}
    },
}));
vi.mock('./sprite.js', () => ({
    PetSprite: class {
        opacity = 255;
        reactive = true;
        readonly handlers = new Map<string, (actor: unknown, event: unknown) => boolean>();
        connect(signal: string, handler: (actor: unknown, event: unknown) => boolean) {
            this.handlers.set(signal, handler);
        }
        drawnAt() {
            return true;
        }
        showFrame() {}
        set_position() {}
        get_position() {
            return [0, 0];
        }
        get_size() {
            return [96, 96];
        }
        remove_all_transitions() {}
        ease() {}
        destroy() {}
    },
    FrameCache: class {
        readonly frames = new Set<string>();
        peek(key: string) {
            return this.frames.has(key) ? {} : undefined;
        }
        get(key: string) {
            this.frames.add(key);
            return {};
        }
        clear() {}
    },
}));

const { Crew } = await import('./crew.js');
const { Pet } = await import('./pet.js');
const { forgetPetEvents, tellPets } = await import('./events.js');
const { step: realStep, play: realPlay } = Pet.prototype;

/** The idle watch's 90 s, which the test fires by hand, and longer than any reaction plays. */
const A_WHILE_MS = 30_000;

/** Two pets, on the floor and still, and `out` for `pets-enabled`. */
function settings() {
    const pets = { out: true };
    const value = {
        raw: {
            connect: (signal: string, callback: () => void) => {
                shell.signals.set(`settings:${signal}`, callback);
                return 1;
            },
            disconnect: () => {},
        },
        get petsEnabled() {
            return pets.out;
        },
        pets: ['octopus', 'penguin'],
        petSpots: {},
        petSize: 'medium',
        petActivity: 'calm',
        petWander: false,
        petRoam: 'floor',
        petHideSharing: false,
        rememberPetSpots: () => {},
    } as unknown as Settings;
    return { pets, value };
}

describe('the pets while the user is away', () => {
    const pets = new Set<InstanceType<typeof Pet>>();
    const played: string[] = [];
    let crew: InstanceType<typeof Crew>;
    let prefs: ReturnType<typeof settings>;

    const asleep = () => [...pets].map(pet => pet.state === 'asleep');
    /** How often the pets' clock woke over `ms`. */
    const wakeups = (ms: number) => shell.pass(ms);
    const goAway = () => {
        shell.state.idle?.();
        shell.pass(A_WHILE_MS);
        expect(asleep()).toEqual([true, true]);
        expect(shell.timers.size).toBe(0);
    };
    const settle = () => {
        shell.pass(A_WHILE_MS);
        expect(asleep()).toEqual([true, true]);
        expect(shell.timers.size).toBe(0);
    };

    beforeEach(() => {
        shell.timers.clear();
        shell.signals.clear();
        shell.state.fullscreen = false;
        pets.clear();
        played.length = 0;
        vi.spyOn(Pet.prototype, 'step').mockImplementation(function (this: InstanceType<typeof Pet>, ...args) {
            pets.add(this);
            return realStep.apply(this, args);
        });
        vi.spyOn(Pet.prototype, 'play').mockImplementation(function (this: InstanceType<typeof Pet>, ...args) {
            played.push(args[0]);
            realPlay.apply(this, args);
        });
        prefs = settings();
        crew = new Crew(prefs.value, {
            capture: () => {},
            activate: () => {},
            pins: () => [],
            scrolling: () => 'none',
            packsRead: () => null,
        });
        crew.enable();
        shell.pass(5000);
    });

    afterEach(() => {
        crew.destroy();
        forgetPetEvents();
        vi.restoreAllMocks();
    });

    it('sleep, with no timer at all', () => {
        goAway();
        expect(wakeups(600_000)).toBe(0);
    });

    it('go back to sleep when monitors that change have set them down again', () => {
        goAway();
        played.length = 0;
        shell.signals.get('layout:monitors-changed')?.();
        expect(asleep()).toEqual([false, false]);
        settle();
        // Straight to sleep: no trick of their own on the way, however overdue one is.
        expect(played).toEqual(['doze', 'doze']);
    });

    it('react to what they hear, and go back to sleep after it', () => {
        goAway();
        played.length = 0;
        tellPets({ kind: 'copied' });
        settle();
        expect(played).toEqual(['wake', 'wake', 'love', 'love', 'doze', 'doze']);
    });

    it('doze off once they show again, when they were hidden as the user left', () => {
        shell.state.fullscreen = true;
        shell.signals.get('display:in-fullscreen-changed')?.();
        shell.state.idle?.();
        shell.pass(A_WHILE_MS);
        expect(shell.timers.size).toBe(0);
        shell.state.fullscreen = false;
        shell.signals.get('display:in-fullscreen-changed')?.();
        settle();
    });

    it('stay awake once the user is back, whatever happens then', () => {
        goAway();
        shell.state.active?.();
        shell.pass(A_WHILE_MS);
        expect(asleep()).toEqual([false, false]);
        shell.signals.get('layout:monitors-changed')?.();
        shell.pass(A_WHILE_MS);
        expect(asleep()).toEqual([false, false]);
        expect(wakeups(10_000)).toBeGreaterThan(0);
    });

    it('come out awake again after being put away while the user was', () => {
        goAway();
        prefs.pets.out = false;
        shell.signals.get('settings:changed::pets-enabled')?.();
        pets.clear();
        prefs.pets.out = true;
        shell.signals.get('settings:changed::pets-enabled')?.();
        shell.pass(A_WHILE_MS);
        expect(asleep()).toEqual([false, false]);
    });
});

describe('a hidden pet', () => {
    type Sprite = { reactive: boolean; handlers: Map<string, (actor: unknown, event: unknown) => boolean> };
    const pets = new Set<InstanceType<typeof Pet>>();
    const sprites = new Set<Sprite>();
    let crew: InstanceType<typeof Crew>;

    const takesThePointer = () => [...sprites].map(sprite => sprite.reactive);
    const fullscreen = (on: boolean) => {
        shell.state.fullscreen = on;
        shell.signals.get('display:in-fullscreen-changed')?.();
    };
    const event = { get_coords: () => [10, 10], get_button: () => 1 };

    beforeEach(() => {
        shell.timers.clear();
        shell.signals.clear();
        shell.state.fullscreen = false;
        pets.clear();
        sprites.clear();
        vi.spyOn(Pet.prototype, 'step').mockImplementation(function (this: InstanceType<typeof Pet>, ...args) {
            pets.add(this);
            sprites.add(this.sprite as unknown as Sprite);
            return realStep.apply(this, args);
        });
        crew = new Crew(settings().value, {
            capture: () => {},
            activate: () => {},
            pins: () => [],
            scrolling: () => 'none',
            packsRead: () => null,
        });
        crew.enable();
        shell.pass(5000);
    });

    afterEach(() => {
        crew.destroy();
        forgetPetEvents();
        vi.restoreAllMocks();
    });

    it('takes no press from the window it is behind, and takes them again once it shows', () => {
        expect(takesThePointer()).toEqual([true, true]);
        fullscreen(true);
        expect(takesThePointer()).toEqual([false, false]);
        fullscreen(false);
        expect(takesThePointer()).toEqual([true, true]);
    });

    it('takes none either when a capture overlay or a recording hid it', () => {
        tellPets({ kind: 'overlay', open: true });
        expect(takesThePointer()).toEqual([false, false]);
        tellPets({ kind: 'overlay', open: false });
        expect(takesThePointer()).toEqual([true, true]);
        // The whole monitor recorded: no room beside it, so they hide until it ends.
        tellPets({ kind: 'recording', rect: { x: 0, y: 0, width: 1920, height: 1080 } });
        shell.pass(100);
        expect(takesThePointer()).toEqual([false, false]);
        tellPets({ kind: 'recording-stopped' });
        shell.pass(100);
        expect(takesThePointer()).toEqual([true, true]);
    });

    it('leaves the wheel to the page during a scrolling capture, although it shows', () => {
        // Clear of both pets, so that neither hides for it.
        const rect = { x: 0, y: 0, width: 400, height: 300 };
        tellPets({ kind: 'scrolling', active: true, rect });
        expect(takesThePointer()).toEqual([false, false]);
        shell.pass(100);
        expect(takesThePointer()).toEqual([false, false]);
        expect([...pets].map(pet => pet.visible)).toEqual([true, true]);
        tellPets({ kind: 'scrolling', active: false, rect: null });
        expect(takesThePointer()).toEqual([true, true]);
    });

    it('keeps the pointer while it is in the hand, until it is let go', () => {
        const [held] = sprites;
        held?.handlers.get('button-press-event')?.(held, event);
        fullscreen(true);
        expect(takesThePointer()).toEqual([true, false]);
        held?.handlers.get('button-release-event')?.(held, event);
        expect(takesThePointer()).toEqual([false, false]);
    });
});
