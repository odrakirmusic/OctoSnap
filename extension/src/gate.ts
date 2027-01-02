// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * One overlay at a time, whoever asks for it (`spec/03` §6).
 *
 * A capture's overlay takes a modal grab, and a second one opened over it fights the first
 * for input with no way back for the user. There are two ways in: the shortcuts, the panel
 * menu and the pets, which `extension.ts` runs; and `BeginCapture` and `PickColor` over
 * D-Bus, which the app, the command line and a link use, and `dbus.ts` runs. Each kept a
 * flag of its own and neither read the other's, so a shortcut pressed while a capture
 * started from the app's icon was up opened a second overlay over the first. This is the
 * one flag, which both ask.
 *
 * Held for as long as the overlay is up, which is not as long as a caller's handle is
 * good: `CancelCapture` ends the handle and cannot take the overlay down.
 */
export class OverlayGate {
    #held = false;
    /** What is to run as soon as the gate is given back. */
    #waiting: (() => void)[] = [];

    /** Whether something has the gate now. */
    get held(): boolean {
        return this.#held;
    }

    /**
     * Takes the gate and answers what gives it back, or `null` when it is taken already.
     *
     * Giving it back twice does nothing the second time, so a `finally` can do it whatever
     * came before, and a holder that finishes late cannot let go of the next one's hold.
     */
    take(): (() => void) | null {
        if (this.#held) return null;
        this.#held = true;
        let given = false;
        return () => {
            if (given) return;
            given = true;
            this.#held = false;
            for (const then of this.#waiting.splice(0)) then();
        };
    }

    /** Runs `then` once nothing has the gate: now, or as it is given back. */
    whenFree(then: () => void): void {
        if (this.#held) this.#waiting.push(then);
        else then();
    }
}
