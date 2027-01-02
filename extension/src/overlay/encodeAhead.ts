// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * Encodes All-In-One's selection while the user is still looking at it (D211), by the rules
 * in `ahead.ts`: this file has the clock, the pixels and the encoder, and decides nothing.
 *
 * The picture goes into memory. A cancelled capture has always left nothing on disk, and
 * a selection that was never confirmed is one the user did not take.
 */

import GLib from 'gi://GLib';

import { AheadPlan, type Picture, type Selecting } from '../ahead.js';
import { type EncodedCapture, type FrozenScreen, encodeFrozenArea } from '../capture.js';
import { error, info } from '../log.js';

/**
 * The encode under way, settled when it ends. The shell's and not one overlay's: an encode
 * cannot be stopped, so one that a cancelled overlay left behind still holds up the next.
 */
let encoding: Promise<void> | null = null;

/**
 * The encode under way, if there is one: resolved when it ends, however it ends. For a
 * capture about to make its own, which cannot begin until then.
 */
export function encodeUnderWay(): Promise<void> | null {
    return encoding;
}

export class EncodeAhead {
    #plan = new AheadPlan();
    #frozen: FrozenScreen | null;
    #timer = 0;
    /** This overlay is to look again when the encode under way ends. */
    #blocked = false;
    #encoded: EncodedCapture | null = null;

    constructor(frozen: FrozenScreen) {
        this.#frozen = frozen;
    }

    /** The selection as it was just drawn, with no button held. */
    changed(selecting: Selecting): void {
        this.#plan.changed(selecting, now());
        this.#look();
    }

    /** A button is held, or nothing is selected. On the path a drag runs at frame rate. */
    interrupted(): void {
        this.#plan.interrupted();
    }

    /** What was encoded for `picture`, or is still being, when that is what it was for. */
    take(picture: Picture): EncodedCapture | null {
        return this.#plan.takes(picture) ? this.#encoded : null;
    }

    /** An encode still running goes on to its end, and nothing is kept of it. */
    destroy(): void {
        if (this.#timer !== 0) GLib.source_remove(this.#timer);
        this.#timer = 0;
        this.#plan.interrupted();
        this.#encoded = null;
        this.#frozen = null;
    }

    #look(): void {
        // A timer already set asks again when it fires, and is told how much longer. So does
        // the end of an encode. And a destroyed overlay has nothing left to encode.
        if (this.#timer !== 0 || this.#blocked || this.#frozen === null) return;
        const next = this.#plan.next(now(), encoding !== null);
        if (next.kind === 'begin') this.#begin(next.picture);
        // Whoever began it, and it may have been an overlay that is gone: this one's timer
        // has fired, so nothing else would ask again for a selection left as it is.
        if (next.kind === 'blocked' && encoding !== null) {
            this.#blocked = true;
            void encoding.then(() => {
                this.#blocked = false;
                this.#look();
            });
        }
        if (next.kind !== 'wait') return;
        this.#timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, Math.ceil(next.ms), () => {
            this.#timer = 0;
            this.#look();
            return GLib.SOURCE_REMOVE;
        });
    }

    #begin(picture: Picture): void {
        if (this.#frozen === null) return;
        const { rect, scale, cursor } = picture;
        const size = `${rect.width}x${rect.height}`;
        this.#plan.began(picture);
        let encoded: EncodedCapture;
        try {
            encoded = encodeFrozenArea(this.#frozen, rect, scale, cursor);
        } catch (e) {
            error('could not encode the selection ahead; the capture will', e);
            this.#plan.failed();
            this.#encoded = null;
            return;
        }
        this.#encoded = encoded;
        info(`encoding the ${size} selection while it is adjusted`);
        encoding = encoded.png.then(
            ({ cost }) => {
                encoding = null;
                info(`the ${size} selection is encoded, in ${cost.encodeMs.toFixed(1)} ms`);
            },
            e => {
                encoding = null;
                error('the selection was not encoded ahead; the capture will', e);
                // Unless a later one has taken its place.
                if (this.#encoded !== encoded) return;
                this.#plan.failed();
                this.#encoded = null;
            },
        );
    }
}

function now(): number {
    return GLib.get_monotonic_time() / 1000;
}
