// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * That the extension lets go of its own settings once it is off and nobody reads them any more
 * (D233). `extension.ts`, `gate.ts`, `later.ts` and `settings.ts` as they are, with stand-ins for
 * everything else; what a capture does is `world.flow`.
 */

import { beforeEach, describe, expect, it, vi } from 'vitest';

interface Opened {
    gone: boolean;
    written: string[];
}
interface Read {
    rememberArea(rect: object, display: string): void;
}
const world = vi.hoisted(() => ({
    sources: new Map<number, () => unknown>(),
    keys: new Map<string, () => void>(),
    gate: null as { take(): (() => void) | null; held: boolean } | null,
    flow: (async () => null) as (settings: Read) => Promise<unknown>,
    /** Cancels what is on screen, as `disable()` has an overlay, a picker and a countdown do. */
    cancel: null as (() => void) | null,
    opened: [] as Opened[],
    /** Uses of settings after they were let go of, and what went wrong. */
    wrong: [] as string[],
}));
const flow = (_mode: unknown, settings: Read) => world.flow(settings);
const only = (settings: Read) => world.flow(settings);

vi.mock('gi://GLib', () => ({
    default: {
        get_monotonic_time: () => 0,
        timeout_add: (_priority: number, _ms: number, run: () => unknown) => {
            const id = world.sources.size + 1;
            world.sources.set(id, run);
            return id;
        },
        source_remove: (id: number) => world.sources.delete(id),
        Variant: class {},
    },
}));
vi.mock('resource:///org/gnome/shell/extensions/extension.js', () => {
    class Raw implements Opened {
        gone = false;
        written: string[] = [];
        #handlers = 0;
        #use<T>(what: string, answer: T): T {
            if (this.gone) world.wrong.push(`${what} after it was let go of`);
            return answer;
        }
        get settings_schema(): object { return this.#use('the schema', { has_key: () => true }); }
        get_boolean = (key: string): boolean => this.#use(key, true);
        get_string = (key: string): string => this.#use(key, '');
        get_int = (key: string): number => this.#use(key, 1);
        set_value = (key: string): void => void this.#use(key, this.written.push(key));
        set_string = (key: string): void => void this.#use(key, this.written.push(key));
        connect = (): number => this.#use('connect', ++this.#handlers);
        disconnect = (): void => void this.#use('disconnect', this.#handlers--);
        run_dispose(): void {
            if (this.#handlers > 0) world.wrong.push('let go of with a handler on it');
            this.gone = true;
        }
    }
    const getSettings = () => {
        const raw = new Raw();
        world.opened.push(raw);
        return raw;
    };
    return { Extension: class { getSettings = getSettings; } };
});
vi.mock('./dbus.js', () => ({
    ShellService: class {
        scrolling = 'none';
        constructor(...given: unknown[]) { world.gate = given[5] as typeof world.gate; }
        export(): void {}
        destroy(): void {}
        pinWindows = () => [];
    },
}));
vi.mock('./keybindings.js', () => ({
    Keybindings: class {
        add = (key: string, run: () => void) => void world.keys.set(key, run);
        destroy = () => world.keys.clear();
    },
}));
vi.mock('./flow.js', () => ({ runCapture: flow }));
vi.mock('./record.js', () => ({ runRecording: only }));
vi.mock('./scroll.js', () => ({ runScrollingCapture: only }));
vi.mock('./overlay/engine.js', () => ({ closeOverlays: () => world.cancel?.() }));
vi.mock('./overlay/window.js', () => ({ closeWindowPickers: () => {} }));
vi.mock('./overlay/countdown.js', () => ({ activeCountdown: () => null }));
vi.mock('./handoff.js', () => ({ Handoff: class { run = async () => {}; } }));
vi.mock('./recording.js', () => ({ RecordingCoordinator: class { isActive = () => false; destroy(): void {} } }));
vi.mock('./desktop.js', () => ({ DesktopIcons: class { destroy(): void {} } }));
vi.mock('./indicator.js', () => ({ Indicator: class { enable(): void {} destroy(): void {} } }));
vi.mock('./pets/crew.js', () => ({ Crew: class { enable(): void {} destroy(): void {} } }));
vi.mock('./pets/packs.js', () => ({ PetPacks: class { start(): void {} stop(): void {} whenRead = async () => {}; } }));
vi.mock('./pets/events.js', () => ({ forgetPetEvents: () => {}, tellPets: () => {} }));
vi.mock('./app.js', () => ({ activateApp: () => {}, stopRecording: () => {} }));
vi.mock('./icons.js', () => ({ forgetIcons: () => {} }));
vi.mock('./notice.js', () => ({ allowNotices: () => {}, forgetNotices: () => {} }));
vi.mock('./log.js', () => ({
    info: () => {},
    setVerbose: () => {},
    forgetLog: () => {},
    error: (what: string, e: unknown) => world.wrong.push(`${what}: ${String(e)}`),
}));

vi.stubGlobal('global', { stage: { connect: () => 1, disconnect: () => {} } });
const { default: OctoSnap } = await import('./extension.js');
const { waitForRedraw } = await import('./later.js');

/** Lets what is waiting on a promise go on. */
const settle = () => new Promise(resolve => setTimeout(resolve, 2));
const turnedOn = () => {
    const extension = Reflect.construct(OctoSnap, []) as InstanceType<typeof OctoSnap>;
    extension.enable();
    return extension;
};
const gone = () => world.opened.map(settings => settings.gone);

beforeEach(() => {
    Object.assign(world, { flow: async () => null, cancel: null, opened: [], wrong: [] });
    world.sources.clear();
});

describe('the extension\'s own settings, once it is off', () => {
    it('are let go of', async () => {
        turnedOn().disable();
        expect(gone()).toEqual([true]);
        await settle();
        expect(world.wrong).toEqual([]);
    });

    it.each(['capture-area', 'all-in-one', 'capture-window', 'self-timer', 'capture-text', 'record-gif', 'scrolling-capture'])(
        'are let go of when it was on the screen with %s, which hears the cancel after that',
        async key => {
            const extension = turnedOn();
            world.flow = () => new Promise(resolve => void (world.cancel = () => resolve(null)));
            world.keys.get(key)!();
            expect(world.gate!.held).toBe(true);
            extension.disable();
            expect(gone()).toEqual([false]);
            await settle();
            expect(world.gate!.held).toBe(false);
            expect(gone()).toEqual([true]);
            expect(world.wrong).toEqual([]);
        },
    );

    it('are let go of at once when a capture was waiting for the next frame, which is dropped', async () => {
        const extension = turnedOn();
        world.flow = () => waitForRedraw();
        world.keys.get('capture-fullscreen')!();
        expect(world.sources.size).toBe(1);
        extension.disable();
        expect(gone()).toEqual([true]);
        await settle();
        expect(world.wrong).toEqual([]);
    });

    it('are kept for a capture that goes on to its file, also when it is on again meanwhile', async () => {
        const extension = turnedOn();
        let written = () => {};
        world.flow = async settings => {
            await new Promise<void>(resolve => void (written = resolve));
            settings.rememberArea({ x: 1, y: 2, width: 3, height: 4 }, '');
            return {};
        };
        world.keys.get('capture-area')!();
        extension.disable();
        const again = turnedOn();
        await settle();
        expect(gone()).toEqual([false, false]);
        written();
        await settle();
        expect(world.opened[0]!.written).toEqual(['last-area', 'last-display']);
        expect(gone()).toEqual([true, false]);
        again.disable();
        expect(gone()).toEqual([true, true]);
        expect(world.wrong).toEqual([]);
    });
});
