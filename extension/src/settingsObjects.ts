// SPDX-License-Identifier: GPL-3.0-or-later

/** Settings objects that nobody reads any more (D233). */

import type Gio from 'gi://Gio';

/** Lets go of settings whose handlers are gone. Nothing reads them after this. */
export function letGo(settings: Gio.Settings): void {
    // Needed, or GNOME Shell can stand still for good (GNOME/gjs#696). An object that is only
    // dropped is freed by GJS's garbage collector, some ten seconds later. While the collector lets
    // go of objects it holds GJS's lock on all of them, and to free a Gio.Settings it needs GLib's
    // lock on the settings. When another program changes a setting, dconf's thread holds that one
    // while it needs GJS's. If the two meet, each waits for the other. This takes the object off
    // GLib's list here, where nothing of GJS's is held. It stays here, in the function: a comment
    // above the import is not in the built file, and GNOME's guidelines ask for the reason.
    settings.run_dispose();
}

/** What `read` finds in settings that were opened for it alone. */
export function readOnce<T>(settings: Gio.Settings, read: (settings: Gio.Settings) => T): T {
    try {
        return read(settings);
    } finally {
        letGo(settings);
    }
}
