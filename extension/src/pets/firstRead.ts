// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * The wait for the pet packs' first reading (`packs.ts`), kept here so it can be tested
 * under Node like `gate.ts` -- no `gi://` imports, and the timer handed in.
 */

/** How long the first reading is waited for before going on without it. */
export const FIRST_READ_WAIT_MS = 2000;

/** Calls `then` after `ms`; the function returned stops it. */
export type Timer = (ms: number, then: () => void) => () => void;

export class FirstRead {
    #done = false;
    /** The wait in progress or over, and how to end it. */
    #wait: Promise<void> | null = null;
    #end: (() => void) | null = null;
    readonly #timer: Timer;
    readonly #late: () => void;

    /** `late` is told when a reading takes longer than anybody waits for. */
    constructor(timer: Timer, late: () => void) {
        this.#timer = timer;
        this.#late = late;
    }

    /**
     * `null` once the reading is done. Until then, a promise that resolves when it is done,
     * after [`FIRST_READ_WAIT_MS`] without it, or on `reset`. `begin` starts the reading,
     * and is called by the first wait only.
     */
    wait(begin: () => void): Promise<void> | null {
        if (this.#done) return null;
        if (this.#wait === null) {
            this.#wait = new Promise(resolve => {
                const stop = this.#timer(FIRST_READ_WAIT_MS, () => {
                    this.#end = null;
                    this.#late();
                    resolve();
                });
                this.#end = () => {
                    this.#end = null;
                    stop();
                    resolve();
                };
            });
            begin();
        }
        return this.#wait;
    }

    /** The reading is done: nobody waits from now on. */
    done(): void {
        this.#done = true;
        this.#end?.();
    }

    /** Whether it is done. */
    get isDone(): boolean {
        return this.#done;
    }

    /** As new, letting go whoever is waiting. */
    reset(): void {
        this.#end?.();
        this.#wait = null;
        this.#done = false;
    }
}
