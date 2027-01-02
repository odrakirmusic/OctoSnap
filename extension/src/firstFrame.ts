// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * Waiting for a window's first frame before `PlaceWindow` places it (D34, D36, D49, D193, D230).
 *
 * A window can be found before it can be placed. Mutter learns its GTK object path with the
 * surface's first commit, and GTK's first commits carry no picture: the role, then the
 * acknowledgement of the first configure. The first buffer comes with the first frame GTK
 * actually renders, and on 2026-10-10 that came 646 ms after the acknowledgement: GTK's
 * Vulkan renderer's first picture with its pipeline and shader caches cold, on battery.
 * Until then Mutter has no size for the window and has not placed it, and when the buffer
 * comes Mutter places the window itself. A window moved before then is moved again, to the
 * middle of the work area, four times out of four in a nested shell, and its frame rect
 * read back has no size. So nothing is placed before the first frame, however long it takes
 * to come.
 *
 * Mutter says that it came with the window's `shown`: it has the picture then, has placed the
 * window and has it in its stack, and has not painted it yet. Until D230 this waited for the
 * actor's `first-frame`, which is a frame later and does not come at all while the overview is
 * open, where no window is painted.
 *
 * No `gi://` imports, so the sequencing can be tested under Node: `dbus.ts` answers these
 * questions with Mutter, `firstFrame.test.ts` with fakes.
 */

/**
 * How long a window may take to draw before it is given up on and not placed.
 *
 * Long, because waiting costs nothing: a window with no buffer shows nothing, so there is
 * nothing on the screen to put right, and a window placed late is placed exactly as one
 * placed early. What it must stay under is the app's patience for the answer
 * (`PLACE_TIMEOUT_MS` in `crates/shell/src/gnome.rs`, which `firstFrame.test.ts` reads).
 * The slowest first frame measured is 646 ms; a first card on battery took 2.8 s from the
 * capture to its placement (D166). A window that has not drawn in ten seconds is a client
 * that has hung, and it goes wherever Mutter puts it if it ever draws.
 */
export const FIRST_FRAME_WAIT_MS = 10_000;

/** What the wait asks of the compositor about one window. */
export interface FirstFrameWindow {
    /**
     * Whether Mutter shows the window. That its frame rect has a size is not enough: GTK gives
     * a pin that is shown again the size it had, before its first buffer (D230).
     */
    drawn(): boolean;
    /**
     * Whether Mutter still manages the window: `isAlive`, which asks the window and never
     * its actor, since the actor may be disposed (D49).
     */
    alive(): boolean;
    /**
     * Calls `then` when Mutter shows the window, from inside its own work on that. Returns the
     * disconnect, which may only be called while the window is alive.
     */
    onShown(then: () => void): () => void;
    /** Calls `then` when Mutter unmanages the window. Returns the disconnect. */
    onUnmanaged(then: () => void): () => void;
    /** Runs `then` before the next redraw, outside any frame (D36). */
    later(then: () => void): void;
    /** Calls `then` once, `ms` from now. Returns the removal, for a timer that has not fired. */
    timer(ms: number, then: () => void): () => void;
}

/** How a wait ends: exactly one of these, once. */
export interface FirstFrameEnds {
    /** The window has drawn: place it. Never called from inside a frame. */
    drawn(): void;
    /** The window closed before it drew, or between drawing and being placed (D49). */
    gone(): void;
    /**
     * The window had not drawn when the wait ran out. It is not placed: Mutter will place
     * it when it draws, and a move made now would be undone then.
     */
    late(): void;
    /** The extension was turned off first. */
    stopped(): void;
}

/**
 * Waits until `window` has drawn, has gone, has run out of `waitMs`, or the wait is
 * abandoned, and ends it with the matching one of `ends`.
 *
 * Returns how to abandon the wait, for `disable()`, or `null` when it ended at once.
 *
 * Releases what it connected exactly once, on whichever path ends it. The window's handler
 * is released only while the window is alive (D49). The timer is not removed after it has fired: removing a fired GLib source is a
 * `GLib-CRITICAL`, and the rule from D32 is that whichever side ends a one-shot source
 * releases its handle.
 */
export function waitForFirstFrame(
    window: FirstFrameWindow,
    ends: FirstFrameEnds,
    waitMs: number,
): (() => void) | null {
    if (!window.alive()) {
        // No actor is not "too early", it is "not composited": the window closed between
        // being found and being waited for.
        ends.gone();
        return null;
    }
    if (window.drawn()) {
        ends.drawn();
        return null;
    }

    // `done` is "released"; `answered` is "one of `ends` has been called". They part only
    // between the window being shown and its later, when everything is released but the answer is
    // still to come.
    let done = false;
    let answered = false;
    let timerFired = false;
    // Replaced below, before anything can call them.
    let stopShown = (): void => {};
    let stopUnmanaged = (): void => {};
    let stopTimer = (): void => {};

    const release = (): void => {
        if (window.alive()) stopShown();
        stopUnmanaged();
        if (!timerFired) stopTimer();
    };
    const answer = (how: () => void): void => {
        if (answered) return;
        answered = true;
        how();
    };
    const end = (how: () => void): void => {
        if (done) return;
        done = true;
        release();
        answer(how);
    };

    stopShown = window.onShown(() => {
        if (done) return;
        done = true;
        release();
        // Mutter is in the middle of showing it here, and placing restacks (D36). A later runs
        // once that is done and before the frame is painted. Whether the window is still
        // there is asked again in it (D49).
        window.later(() => {
            if (answered) return;
            answer(window.alive() ? ends.drawn : ends.gone);
        });
    });
    // Without this a window closed before it drew would hold the wait, and its caller's
    // answer, until the timer ran out (D49 had the timer at 500 ms, so it did not show).
    stopUnmanaged = window.onUnmanaged(() => end(ends.gone));
    stopTimer = window.timer(waitMs, () => {
        timerFired = true;
        end(ends.late);
    });
    // An abandon between the two answers `stopped` at once: the
    // later still runs, since Mutter does not take it back, but it finds the wait answered
    // and places nothing for an extension that has been turned off.
    return () => (done ? answer(ends.stopped) : end(ends.stopped));
}
