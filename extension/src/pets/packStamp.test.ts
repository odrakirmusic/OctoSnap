// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from 'vitest';

import { StampCache, packKey } from './packStamp.js';

const json = { size: 900, modified: 1_700_000_000_000_000 };
const sheet = { size: 40_000, modified: 1_700_000_000_250_000 };

describe('the key a pack is kept by', () => {
    it('is the same for files as they were', () => {
        expect(packKey('/p/cat', json, sheet)).toBe(packKey('/p/cat', { ...json }, { ...sheet }));
    });

    it('changes with either file\'s size or time, and with the folder', () => {
        const key = packKey('/p/cat', json, sheet);
        expect(packKey('/p/cat', { ...json, size: 901 }, sheet)).not.toBe(key);
        expect(packKey('/p/cat', json, { ...sheet, modified: sheet.modified + 1 })).not.toBe(key);
        // A pack of the same id in a system folder, once the user's copy is taken away.
        expect(packKey('/usr/share/octosnap/pets/cat', json, sheet)).not.toBe(key);
        // The two files' stamps are not interchangeable.
        expect(packKey('/p/cat', sheet, json)).not.toBe(key);
    });
});

describe('the decoded packs kept between readings', () => {
    it('gives back a result only while its files are unchanged', () => {
        const cache = new StampCache<string>();
        const key = packKey('/p/cat', json, sheet);
        expect(cache.get('cat', key)).toBeUndefined();
        cache.set('cat', key, 'decoded');
        expect(cache.get('cat', key)).toBe('decoded');
        expect(cache.get('cat', packKey('/p/cat', json, { ...sheet, size: 1 }))).toBeUndefined();
        expect(cache.get('dog', key)).toBeUndefined();
    });

    it('forgets the packs no longer in the folder', () => {
        const cache = new StampCache<string>();
        cache.set('cat', 'k1', 'a');
        cache.set('dog', 'k2', 'b');
        cache.keepOnly(['dog']);
        expect(cache.size).toBe(1);
        expect(cache.get('cat', 'k1')).toBeUndefined();
        expect(cache.get('dog', 'k2')).toBe('b');
        cache.clear();
        expect(cache.size).toBe(0);
    });
});
