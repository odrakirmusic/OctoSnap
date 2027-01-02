// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * What `notice.ts` says of a capture that failed (D225), apart from the shell it says it
 * through, so the words can be tested. No `gi://` imports.
 */

/** What the user asked for and did not get. */
export type Lost = 'screenshot' | 'text' | 'recording' | 'scrolling';

/**
 * Why. `full`, `denied` and `missing` are the file system's answers when a picture is
 * written, and `other` is everything else, in its own words.
 */
export type Reason =
    | { kind: 'full' | 'denied' | 'missing' }
    | { kind: 'other'; message: string };

export interface Words {
    title: string;
    body: string;
}

/**
 * The notice for something that failed in this half. `shuttered` is whether the shutter had
 * sounded by then, which only a screenshot has.
 */
export function failureWords(lost: Lost, reason: Reason, shuttered = false): Words {
    return { title: failureTitle(lost, shuttered), body: reasonWords(reason) };
}

function failureTitle(lost: Lost, shuttered: boolean): string {
    switch (lost) {
        // The shutter has sounded and the picture has flown to its corner by the time it
        // turns out that it cannot be written, so "not taken" would contradict what the user
        // saw. The reason does not tell the two apart: a used-up quota and a disk that fails
        // have no code of their own in Gio, and are `other` like a window without the focus.
        case 'screenshot':
            return shuttered ? 'The screenshot was not saved' : 'The screenshot was not taken';
        case 'text':
            return 'The text was not read';
        case 'recording':
            return 'The recording did not start';
        case 'scrolling':
            return 'The scrolling capture did not start';
    }
}

function reasonWords(reason: Reason): string {
    switch (reason.kind) {
        case 'full':
            return 'There is no space left on the disk.';
        case 'denied':
            return 'The folder for new captures cannot be written to.';
        case 'missing':
            return 'The folder for new captures could not be made.';
        case 'other': {
            // Written to end a log line or the command line's own sentence, and one of its own here.
            const message = reason.message.trim();
            const begun = message.charAt(0).toUpperCase() + message.slice(1);
            return /[.!?]$/.test(begun) ? begun : `${begun}.`;
        }
    }
}

/**
 * The notice for something this half handed over and the app did not take, because it is not
 * installed or did not start. A screenshot is on disk by then with what the app needs to
 * find it (`spec/10` §8), and the other two have not begun.
 */
export function undeliveredWords(lost: Lost): Words {
    switch (lost) {
        case 'screenshot':
        case 'text':
            return {
                title: 'OctoSnap did not start',
                body: 'The capture is kept, and is in the history once OctoSnap runs again.',
            };
        case 'recording':
        case 'scrolling':
            return {
                title: failureTitle(lost, false),
                body: 'OctoSnap itself did not start.',
            };
    }
}
