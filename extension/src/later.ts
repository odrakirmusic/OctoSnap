// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * Waiting for the compositor to paint, before a grab and after an overlay has opened.
 *
 * `spec/03` §3 requires the overlay to hide itself for one frame before a grab, so its
 * chrome is never in the shot. That is only meaningful if the code can *wait* for the
 * frame, which is what this does.
 *
 * It waits on a timer, for two frames' time. Mutter's laters run before a redraw and never
 * after one: `Meta.LaterType` has no `AFTER_REDRAW`. This module used to look for one
 * first, and on every GNOME Shell it has run on the lookup found nothing and the timer did
 * the waiting. What is new is that each wait is a source `disable()` can remove, which the
 * review at extensions.gnome.org requires of every one (D135).
 */

import GLib from 'gi://GLib';

/** Two frames at 60 Hz, enough for hidden actors to be off screen. */
const WAIT_MS = 34;

/** The waits still running. */
const pending = new Set<number>();

export function waitForRedraw(): Promise<void> {
    return new Promise(resolve => {
        const id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, WAIT_MS, () => {
            pending.delete(id);
            resolve();
            return GLib.SOURCE_REMOVE;
        });
        pending.add(id);
    });
}

/** The stage's handlers still waiting for a paint. */
const painting = new Set<number>();

/**
 * Runs `then` once, at the end of the stage's next paint: what was put on the stage before
 * the call is in the frame that has just been drawn, so work done here costs that frame
 * nothing.
 */
export function afterNextPaint(then: () => void): void {
    const id = global.stage.connect('after-paint', () => {
        global.stage.disconnect(id);
        painting.delete(id);
        then();
    });
    painting.add(id);
}

/**
 * For `disable()`: every wait's source removed, and its promise never settled. A capture
 * waiting here is about to read the live screen, and the extension turning off, often
 * because the screen is locking, is no moment to read it. With the source gone nothing holds
 * the promise, so the capture is dropped with it. A capture cut from a snapshot does not
 * wait here (D211): its pixels are from before, so it goes on and is written. What was to
 * run after a paint does not.
 *
 * Answers whether one was dropped, which then never gives the overlay's gate back.
 */
export function forgetRedrawWaits(): boolean {
    const dropped = pending.size > 0;
    for (const id of pending) GLib.source_remove(id);
    pending.clear();
    for (const id of painting) global.stage.disconnect(id);
    painting.clear();
    return dropped;
}
