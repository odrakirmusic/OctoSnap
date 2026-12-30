// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * What a pack's reading is kept by between readings of the folder (`packs.ts`).
 *
 * Decoding a sheet is a per-pixel loop on the shell's main loop, the one piece of a reading
 * that cannot be made asynchronous, and the folder is read again on any change in it. So a
 * pack whose two files are as they were is not decoded again: its last result is used.
 * "As they were" is the folder the pack was read from and each file's size and modification
 * time, which is what an editor's save or a copy changes.
 */

/** A file's size in bytes and its modification time in microseconds. */
export interface FileStamp {
    size: number;
    modified: number;
}

/** The key a pack's result is kept under: its folder, and its `pet.json` and `sheet.png`. */
export function packKey(from: string, json: FileStamp, sheet: FileStamp): string {
    return `${from}\n${json.size}@${json.modified}\n${sheet.size}@${sheet.modified}`;
}

/** The last result for each pack id, good for as long as its key is the same. */
export class StampCache<T> {
    #entries = new Map<string, { key: string; value: T }>();

    /** The result kept for `id`, or `undefined` when there is none or its files changed. */
    get(id: string, key: string): T | undefined {
        const entry = this.#entries.get(id);
        return entry !== undefined && entry.key === key ? entry.value : undefined;
    }

    set(id: string, key: string, value: T): void {
        this.#entries.set(id, { key, value });
    }

    /** Forgets every pack not in `ids`: one taken out of the folder is not kept. */
    keepOnly(ids: Iterable<string>): void {
        const wanted = new Set(ids);
        for (const id of [...this.#entries.keys()]) if (!wanted.has(id)) this.#entries.delete(id);
    }

    clear(): void {
        this.#entries.clear();
    }

    get size(): number {
        return this.#entries.size;
    }
}
