// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * Tells the user about a capture that failed (D225).
 *
 * The shutter sounds and the picture flies to its corner before the file is written (D127),
 * so a capture that finds the disk full looks like one that worked, and nothing said
 * otherwise: the shell's log had the reason, and no card came.
 *
 * Said here and not through the app, for two reasons. The app never hears of a capture that
 * was not written, and a full disk or an app that does not start is when it is least able to
 * speak. And it needs nothing new between the two halves, so either can be older.
 *
 * The app's own rule holds for these notices too (`notify.rs`): a failure always speaks,
 * whatever the Notifications switch says, and the next one takes its place in the tray
 * instead of joining it.
 *
 * Module state, as D135 allows it: `extension.ts` turns it on in `enable()` and off in
 * `disable()`, which takes the notice away. While it is off nothing is said, so a capture
 * that comes apart because the screen locked or the extension went is not reported.
 */

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as MessageTray from 'resource:///org/gnome/shell/ui/messageTray.js';

import { APP_SYMBOLIC, icon } from './icons.js';
import { type Lost, type Reason, type Words, failureWords, undeliveredWords } from './noticeWords.js';
import { error, info } from './log.js';

let on = false;
let source: MessageTray.Source | null = null;

/** For `enable()`. */
export function allowNotices(): void {
    on = true;
}

/** For `disable()`: the notice on screen or in the tray goes, and no other comes. */
export function forgetNotices(): void {
    on = false;
    source?.destroy(MessageTray.NotificationDestroyedReason.SOURCE_CLOSED);
    source = null;
}

/** Says that what the user asked for failed with `e`, and for a screenshot, how far it got. */
export function tellFailed(lost: Lost, e: unknown, shuttered = false): void {
    show(failureWords(lost, reasonOf(e), shuttered));
}

/**
 * Says that the app did not take what it was handed, unless `e` is only that no answer came
 * in time: a cold start on a busy machine takes longer than the call waits, and the app gets
 * the message all the same.
 */
export function tellUndelivered(lost: Lost, e: unknown): void {
    if (e instanceof GLib.Error && e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.TIMED_OUT)) return;
    show(undeliveredWords(lost));
}

function reasonOf(e: unknown): Reason {
    if (e instanceof GLib.Error) {
        const is = (code: number) => e.matches(Gio.IOErrorEnum, code);
        if (is(Gio.IOErrorEnum.NO_SPACE)) return { kind: 'full' };
        if (is(Gio.IOErrorEnum.PERMISSION_DENIED) || is(Gio.IOErrorEnum.READ_ONLY)) return { kind: 'denied' };
        if (is(Gio.IOErrorEnum.NOT_FOUND) || is(Gio.IOErrorEnum.NOT_DIRECTORY)) return { kind: 'missing' };
        // Not an `Error` in GJS, and as a string it begins with the name of its domain.
        return { kind: 'other', message: e.message };
    }
    return { kind: 'other', message: e instanceof Error ? e.message : String(e) };
}

/** Nothing thrown here may take the place of the failure it was called for. */
function show({ title, body }: Words): void {
    if (!on) return;
    try {
        // The last one goes first. Its source goes with it, having nothing left to show.
        source?.destroy(MessageTray.NotificationDestroyedReason.REPLACED);
        const made = new MessageTray.Source({ title: 'OctoSnap', icon: icon(APP_SYMBOLIC) });
        made.connect('destroy', () => {
            if (source === made) source = null;
        });
        source = made;
        Main.messageTray.add(made);
        made.addNotification(new MessageTray.Notification({ source: made, title, body }));
        info(`told the user: ${title}: ${body}`);
    } catch (e) {
        error(`could not tell the user: ${title}: ${body}`, e);
    }
}
