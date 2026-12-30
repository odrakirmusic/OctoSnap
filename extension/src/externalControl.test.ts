// SPDX-License-Identifier: GPL-3.0-or-later

import { readFileSync } from 'node:fs';

import { describe, expect, it } from 'vitest';

import { METHOD_KINDS, mayCall } from './externalControl.js';

const read = (path: string) => readFileSync(new URL(path, import.meta.url), 'utf8');

// Read as text, as `interface.test.ts` does: `dbus.ts` imports gi modules as values.
const dbus = read('./dbus.ts');
const declared = [...dbus.matchAll(/<method name="(\w+)">/g)].map(m => m[1] ?? '');

describe('the switch for the command line and links', () => {
    it('lets everyone in while it is on, without asking who', () => {
        let asked = false;
        const isTheApp = () => {
            asked = true;
            return false;
        };
        expect(mayCall(true, isTheApp)).toBe(true);
        expect(asked).toBe(false);
    });

    it('lets only the app in while it is off', () => {
        expect(mayCall(false, () => true)).toBe(true);
        expect(mayCall(false, () => false)).toBe(false);
    });

    it('has a kind for every method the interface declares, and for nothing else', () => {
        expect(declared.length).toBeGreaterThan(20);
        expect(declared.filter(name => !(name in METHOD_KINDS))).toEqual([]);
        expect(Object.keys(METHOD_KINDS).filter(name => !declared.includes(name))).toEqual([]);
    });

    it('is asked by every entry point before it does anything', () => {
        const entries = Object.entries(METHOD_KINDS).filter(([, kind]) => kind === 'entry');
        expect(entries.map(([name]) => name)).toContain('BeginCapture');
        for (const [name] of entries) {
            // An entry point must be `*Async`, the only form GJS hands the sender to, and
            // no plain method of the same name may exist, since GJS would prefer it.
            const start = dbus.indexOf(`    ${name}Async(`);
            expect(start, `${name}Async`).toBeGreaterThan(0);
            expect(dbus.includes(`    ${name}(`), `a plain ${name}`).toBe(false);
            const body = dbus.slice(start, dbus.indexOf('\n    }\n', start));
            expect(body, name).toContain('this.#refusedWhileOff(invocation)');
        }
    });
});
