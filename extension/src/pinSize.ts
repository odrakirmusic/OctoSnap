// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * Has Mutter count a pin at its size again on a monitor of another scale (`landing.ts`, D226).
 * What the app places is seen to as it is placed. A pin is dragged as well, which the app has
 * no call for, and Mutter takes it along itself when its monitor goes or changes its scale.
 */

import GLib from 'gi://GLib';
import type Meta from 'gi://Meta';

import { isAlive } from './cards.js';
import { type Landings, miscounted } from './landing.js';

export class PinSize {
    readonly #window: Meta.Window;
    readonly #landings: Landings;
    readonly #handlers: [Meta.Window | Meta.Display, number][];
    #later = 0;

    /** `onGone` is called when the window closes; `destroy` is then the caller's to call. */
    constructor(window: Meta.Window, landings: Landings, onGone: () => void) {
        this.#window = window;
        this.#landings = landings;
        this.#handlers = [
            [window, window.connect('unmanaged', onGone)],
            [global.display, global.display.connect('window-entered-monitor', (_display, _monitor, entered) => {
                if (entered === window) this.#queue();
            })],
            [global.display, global.display.connect('grab-op-end', () => this.#queue())],
        ];
    }

    /**
     * The monitors have changed. Mutter asks every window for its size itself then, and holds it on
     * the screen by that one. Asked for here, where it stood, a pin was left off the edge.
     */
    forget(): void {
        if (this.#later !== 0) GLib.source_remove(this.#later);
        this.#later = 0;
    }

    destroy(): void {
        this.forget();
        for (const [object, id] of this.#handlers) object.disconnect(id);
    }

    /** Off the signal, which comes in the middle of Mutter's own handling. */
    #queue(): void {
        if (this.#later !== 0 || !isAlive(this.#window) || !miscounted(this.#window)) return;
        this.#later = GLib.idle_add(GLib.PRIORITY_HIGH_IDLE, () => {
            this.#later = 0;
            this.#ask();
            return GLib.SOURCE_REMOVE;
        });
    }

    /**
     * Where it is, as the user's own, which may lie past an edge. Not in the middle of a drag,
     * which the answer would take back to where the pin was when it was asked; the end of the
     * drag comes here again. Nor while it is being placed, which sees to it itself.
     */
    #ask(): void {
        if (global.display.is_grabbed() || this.#landings.has(this.#window) || !miscounted(this.#window)) return;
        this.#landings.place(this.#window, this.#landings.asItIs(this.#window), null);
    }
}
