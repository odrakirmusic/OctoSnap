// SPDX-License-Identifier: GPL-3.0-or-later

/** That the settings GNOME's switch opens for itself go with the button it is in (D233). */

import { beforeEach, describe, expect, it, vi } from 'vitest';

const opened = vi.hoisted(() => [] as { handlers: number; gone: boolean; run_dispose(): void }[]);

vi.mock('gi://Clutter', () => ({ default: { ActorAlign: {} } }));
vi.mock('gi://GLib', () => ({ default: { Variant: class {} } }));
vi.mock('gi://St', () => {
    class Actor { add_child(): void {} }
    return { default: { BoxLayout: Actor, Icon: Actor, Label: Actor } };
});
vi.mock('resource:///org/gnome/shell/ui/animation.js', () => ({ Spinner: class {} }));
vi.mock('resource:///org/gnome/shell/ui/main.js', () => ({ panel: { addToStatusArea: () => {} } }));
vi.mock('resource:///org/gnome/shell/ui/panelMenu.js', () => ({
    Button: class {
        menu = { connect: () => 1, addMenuItem: () => {} };
        add_child(): void {}
        /** GNOME takes its handlers off as the switch goes with it (`signalTracker.js`). */
        destroy(): void {
            for (const settings of opened) settings.handlers = 0;
        }
    },
}));
vi.mock('resource:///org/gnome/shell/ui/popupMenu.js', () => {
    class Item {
        label = { text: '' };
        connect = () => 1;
        add_child(): void {}
    }
    class SwitchItem extends Item {
        _switch: { _a11ySettings: (typeof opened)[number] };
        constructor() {
            super();
            const settings = {
                handlers: 1,
                gone: false,
                run_dispose(): void {
                    if (this.handlers > 0) throw new Error('let go of with GNOME\'s handler on it');
                    this.gone = true;
                },
            };
            opened.push(settings);
            this._switch = { _a11ySettings: settings };
        }
    }
    return { PopupMenuItem: Item, PopupSeparatorMenuItem: Item, PopupSwitchMenuItem: SwitchItem };
});
vi.mock('./icons.js', () => ({ APP_SYMBOLIC: '', icon: () => null }));
vi.mock('./app.js', () => ({ activateApp: () => {} }));
vi.mock('./overlay/countdown.js', () => ({ activeCountdown: () => null }));
vi.mock('./log.js', () => ({
    info: () => {},
    error: (what: string, e: unknown) => { throw new Error(`${what}: ${String(e)}`); },
}));

const { Indicator } = await import('./indicator.js');

/** The button, and what it hears when `show-indicator` changes. */
function shown() {
    let changed = () => {};
    const raw = { connect: (_signal: string, then: () => void) => ((changed = then), 1), disconnect: () => {} };
    const settings = { raw, showIndicator: true, petsEnabled: true };
    const indicator = new Indicator(settings as never, {} as never);
    indicator.enable();
    return { indicator, show: (on: boolean) => ((settings.showIndicator = on), changed()) };
}

beforeEach(() => void opened.splice(0));

describe('the settings of the switch in the menu', () => {
    it('are let go of when the extension is turned off', () => {
        const { indicator } = shown();
        expect(opened.map(({ gone }) => gone)).toEqual([false]);
        indicator.destroy();
        expect(opened.map(({ gone }) => gone)).toEqual([true]);
    });

    it('are let go of when the button is hidden, and the next button has its own', () => {
        const { indicator, show } = shown();
        show(false);
        show(true);
        expect(opened.map(({ gone }) => gone)).toEqual([true, false]);
        indicator.destroy();
        expect(opened.map(({ gone }) => gone)).toEqual([true, true]);
    });
});
