// SPDX-License-Identifier: GPL-3.0-or-later

/** That the background's settings are let go of once `GetWallpaper` has read them (D233). */

import { expect, it, vi } from 'vitest';

const opened = vi.hoisted(() => [] as { id: string; gone: boolean }[]);

vi.mock('gi://Gio', () => {
    class Settings {
        #now: (typeof opened)[number];
        constructor({ settings_schema }: { settings_schema: { id: string } }) {
            this.#now = { id: settings_schema.id, gone: false };
            opened.push(this.#now);
        }
        get_string(): string {
            if (this.#now.gone) throw new Error('read after it was let go of');
            return '';
        }
        run_dispose(): void { this.#now.gone = true; }
    }
    return { default: {
        Settings,
        SettingsSchemaSource: { get_default: () => ({ lookup: (id: string) => ({ id, has_key: () => true }) }) },
        DBus: { session: { call_sync: () => ({ deep_unpack: () => [':1.7'] }) } },
        DBusCallFlags: { NONE: 0 },
    } };
});
vi.mock('gi://GLib', () => ({ default: {
    Variant: class { constructor(readonly type: string, readonly value: unknown) {} },
    VariantType: class {},
} }));
vi.mock('gi://Meta', () => ({ default: {} }));
vi.mock('gi://Shell', () => ({ default: {} }));
vi.mock('gi://St', () => ({ default: {} }));
vi.mock('resource:///org/gnome/shell/ui/main.js', () => ({}));
vi.mock('resource:///org/gnome/shell/ui/screenshot.js', () => ({ PickPixel: class {} }));
vi.mock('./cards.js', () => ({ CardFocus: class {} }));
vi.mock('./capture.js', () => ({}));
vi.mock('./flow.js', () => ({ IMPLEMENTED_MODES: [] }));
vi.mock('./app.js', () => ({}));
vi.mock('./handoff.js', () => ({ Handoff: class {} }));
vi.mock('./firstFrame.js', () => ({}));
vi.mock('./layout.js', () => ({}));
vi.mock('./landing.js', () => ({ Landings: class {} }));
vi.mock('./scroll.js', () => ({}));
vi.mock('./scrollAssist.js', () => ({}));
vi.mock('./pinShadow.js', () => ({ PinShadows: class {} }));
vi.mock('./pinSize.js', () => ({}));
vi.mock('./shadow.js', () => ({}));
vi.mock('./pets/events.js', () => ({}));
vi.mock('./pets/packWire.js', () => ({}));
vi.mock('./sound.js', () => ({}));
vi.mock('./settingsBridge.js', () => ({ SettingsBridge: class {} }));
vi.mock('./spool.js', () => ({}));
vi.mock('./files.js', () => ({}));
vi.mock('./log.js', () => ({ info: () => {}, error: (what: string, e: unknown) => { throw new Error(`${what}: ${String(e)}`); } }));

const { ShellService } = await import('./dbus.js');

it('reads the background once and lets its settings go', async () => {
    const answers: unknown[] = [];
    const invocation = {
        get_sender: () => ':1.7',
        return_value: (answer: { value: unknown }) => answers.push(answer.value),
        return_error_literal: (...what: unknown[]) => answers.push(what),
    };
    const service = new ShellService({ appApiEnabled: true } as never);
    service.GetWallpaperAsync([true], invocation as never);
    await new Promise(resolve => setTimeout(resolve, 2));
    expect(answers).toEqual([['']]);
    expect(opened).toEqual([{ id: 'org.gnome.desktop.background', gone: true }]);
});
