// SPDX-License-Identifier: GPL-3.0-or-later

/** That no settings object is left to GJS's collector, which can stop GNOME Shell for good (D233). */

import { beforeEach, describe, expect, it, vi } from 'vitest';

const opened = vi.hoisted(() => [] as { id: string; path: string | undefined; gone: boolean; handlers: number }[]);

vi.mock('gi://GLib', () => ({ default: {} }));
vi.mock('gi://Gio', () => {
    const KEYS: Record<string, string[]> = {
        'org.gnome.settings-daemon.plugins.media-keys': ['custom-keybindings'],
        'org.gnome.settings-daemon.plugins.media-keys.custom-keybinding': ['name', 'binding'],
        'org.gnome.shell.keybindings': ['screenshot'],
        'io.github.odrakirmusic.OctoSnap': ['gif-fps'],
    };
    const schema = (id: string) => ({
        id,
        has_key: (key: string) => KEYS[id]!.includes(key),
        list_keys: () => KEYS[id]!,
        get_key: () => ({ get_value_type: () => ({ dup_string: () => 'as' }) }),
    });
    class Settings {
        settings_schema: ReturnType<typeof schema>;
        #now: (typeof opened)[number];
        constructor({ settings_schema, path }: { settings_schema: ReturnType<typeof schema>; path?: string }) {
            this.settings_schema = settings_schema;
            this.#now = { id: settings_schema.id, path, gone: false, handlers: 0 };
            opened.push(this.#now);
        }
        #read<T>(value: T): T {
            if (this.#now.gone) throw new Error(`${this.#now.id} is read after it was let go of`);
            return value;
        }
        get_strv = (): string[] => this.#read(['/one/', '/two/']);
        get_string = (key: string): string => this.#read(`${key} of ${this.#now.path}`);
        get_int = (): number => this.#read(24);
        get_value = (): object => this.#read({});
        connect = (): number => ++this.#now.handlers;
        disconnect = (): void => void this.#now.handlers--;
        run_dispose(): void {
            if (this.#now.handlers > 0) throw new Error(`${this.#now.id} still has a handler`);
            this.#now.gone = true;
        }
    }
    return { default: { Settings, SettingsSchemaSource: { get_default: () => ({ lookup: (id: string) => KEYS[id] ? schema(id) : null }) } } };
});

const { OWN_SCHEMA, SettingsBridge } = await import('./settingsBridge.js');
const { readGifDefaults } = await import('./appDefaults.js');

beforeEach(() => void opened.splice(0));

describe('settings that are opened to be read once', () => {
    it('are let go of: the app\'s, for the recording row', () => {
        expect(readGifDefaults().fps).toBe(24);
        expect(opened).toMatchObject([{ id: 'io.github.odrakirmusic.OctoSnap', gone: true }]);
    });

    it('are let go of: each custom shortcut\'s', () => {
        const own = { settings_schema: { id: OWN_SCHEMA, list_keys: () => [] }, connect: () => 1, disconnect: () => {}, run_dispose: vi.fn() };
        const bridge = new SettingsBridge(own as never);
        bridge.watch(() => {});
        expect(bridge.keybindings().slice(-2)).toEqual([
            ['org.gnome.settings-daemon.plugins.media-keys.custom-keybinding', 'name of /one/', ['binding of /one/']],
            ['org.gnome.settings-daemon.plugins.media-keys.custom-keybinding', 'name of /two/', ['binding of /two/']],
        ]);
        expect(opened.filter(({ path }) => path !== undefined).map(({ gone }) => gone)).toEqual([true, true]);
        expect(opened.filter(({ path }) => path === undefined).map(({ gone }) => gone)).toEqual([false, false]);

        bridge.destroy();
        expect(opened.every(({ gone }) => gone)).toBe(true);
        expect(own.run_dispose).not.toHaveBeenCalled();
    });
});
