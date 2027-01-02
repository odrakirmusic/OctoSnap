// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * When a selection's picture is encoded before it is confirmed (D211).
 *
 * The PNG encode is nearly all of what a large capture takes, up to 950 ms for a photograph
 * on a 1920x1200 screen, and nothing an extension can pass makes GNOME Shell's faster
 * (D140). But All-In-One leaves the selection up until it is confirmed, over a frozen screen
 * whose pixels are already final, so the encode can run while the user is still looking at
 * it. The capture then has its file the moment it is confirmed.
 *
 * What that must not do is get in the way, and two things about the encode make it able to.
 * It cannot be stopped, and one runs at a time: a picture nobody wants any more still holds
 * up the next. And it begins by reading the pixels back from the GPU, one long callback on
 * the compositor's main loop: 28 ms for that screen, and 76 for one of 3840x2160, whose
 * encode takes up to 3.1 s. D140 accepted that once per capture and for nothing that
 * repeats. So a selection has to have been left alone for a while, has to be big enough for
 * the encode to be felt, and has to be one the user is likely to confirm as it is; and a
 * second start in one overlay waits longer than the first, and is the last.
 *
 * No `gi://` imports, so the rules are tested under Node. `overlay/encodeAhead.ts` is what
 * keeps the clock and does the encoding.
 */

import type { Rect } from './place.js';

/** How long a selection must have been left alone before its picture is encoded. */
export const SETTLE_MS = 250;

/**
 * And once a picture has been encoded for nothing in this overlay. The user is adjusting, so
 * the next pause is likely another of the same. Longer than the slowest encode measured, so
 * a third version of the selection is not begun on until the user has really stopped.
 */
export const SETTLE_AGAIN_MS = 1000;

/** How many pictures one overlay may begin: each is a readback on the main loop. */
export const MOST_BEGUN = 2;

/**
 * The fewest physical pixels worth encoding ahead. The slowest pictures take 410 ms a
 * megapixel, so a quarter of one takes 100 ms at worst, which is about what a capture can
 * spend on its file and still have its card up inside `spec/10` §7's 300 ms. A smaller
 * selection costs exactly what it did.
 */
export const WORTH_PX = 250_000;

/**
 * The modes whose capture is cut from the frozen screen. Timer, Scrolling and Record take
 * the live one (D208), and Window opens the picker, which reads the window itself.
 */
const FROZEN_MODES: ReadonlySet<string> = new Set(['area', 'fullscreen', 'ocr']);

/** What a file is made from. Two that are the same are the same file, byte for byte. */
export interface Picture {
    /** Logical, on the stage. */
    rect: Rect;
    /** The selection's monitor's. */
    scale: number;
    /** Whether the pointer is drawn into it (`CAP-11`). */
    cursor: boolean;
}

/** The overlay's selection, with no button held. */
export interface Selecting extends Picture {
    /** The toolbar's mode. */
    mode: string;
    /** The selection is a whole monitor. */
    whole: boolean;
    /** The selection is the last one, as the overlay restored it. */
    restored: boolean;
}

/** What to do about the selection now. */
export type Next =
    /** Encode this. */
    | { kind: 'begin'; picture: Picture }
    /** Ask again after this long. */
    | { kind: 'wait'; ms: number }
    /** Ask again once the encode under way has ended. */
    | { kind: 'blocked' }
    /** Nothing, until something changes. */
    | { kind: 'nothing' };

const NOTHING: Next = { kind: 'nothing' };

/** One overlay's plan. Times are in milliseconds, on any clock that does not go back. */
export class AheadPlan {
    /** What would be captured, or `null` while a button is held or nothing is selected. */
    #selecting: Selecting | null = null;
    #changedAt = 0;
    #begun: Picture | null = null;
    #count = 0;

    /** The selection as it is now. The wait starts again only if that is a change. */
    changed(selecting: Selecting, now: number): void {
        const was = this.#selecting;
        this.#selecting = selecting;
        if (was === null || was.mode !== selecting.mode || !samePicture(was, selecting))
            this.#changedAt = now;
    }

    /**
     * A button is held, or there is no selection. What was encoded is kept: a click on the
     * selection confirms it, and moves it by a pixel or two on the way.
     */
    interrupted(): void {
        this.#selecting = null;
    }

    /** `encoding` is whether a picture is still being encoded, this overlay's or another's. */
    next(now: number, encoding: boolean): Next {
        const selecting = this.#selecting;
        if (selecting === null || !worthIt(selecting) || this.#count >= MOST_BEGUN) return NOTHING;
        if (this.takes(selecting)) return NOTHING;
        // One at a time: a second would only wait behind the first, and be harder to be rid of.
        if (encoding) return { kind: 'blocked' };
        const settle = this.#count === 0 ? SETTLE_MS : SETTLE_AGAIN_MS;
        const left = this.#changedAt + settle - now;
        if (left > 0) return { kind: 'wait', ms: left };
        const { rect, scale, cursor } = selecting;
        return { kind: 'begin', picture: { rect, scale, cursor } };
    }

    /** `picture` is being encoded, in place of whatever was before it. */
    began(picture: Picture): void {
        this.#begun = picture;
        this.#count += 1;
    }

    /** The encode came to nothing, so the capture makes its own. */
    failed(): void {
        this.#begun = null;
    }

    /** Whether what was encoded, or still is being, is the file a capture of `picture` needs. */
    takes(picture: Picture): boolean {
        return this.#begun !== null && samePicture(this.#begun, picture);
    }
}

/** Whether a selection left as it is would be worth a readback and an encode. */
function worthIt(selecting: Selecting): boolean {
    if (!FROZEN_MODES.has(selecting.mode)) return false;
    // A restored area is usually about to be redrawn; a whole screen has nothing to redraw.
    if (selecting.restored && !selecting.whole) return false;
    const { rect, scale } = selecting;
    return Math.round(rect.width * scale) * Math.round(rect.height * scale) >= WORTH_PX;
}

function samePicture(a: Picture, b: Picture): boolean {
    return (
        a.rect.x === b.rect.x &&
        a.rect.y === b.rect.y &&
        a.rect.width === b.rect.width &&
        a.rect.height === b.rect.height &&
        a.scale === b.scale &&
        a.cursor === b.cursor
    );
}
