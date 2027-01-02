// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * `spec/08` §9's "Enable CLI / URL scheme" (`api-enabled`), as the shell half keeps it.
 *
 * The switch is the app's key, and the app checks it for the command line, the links and
 * its own `capture` action. But every one of those ends in this extension's `BeginCapture`,
 * which any process on the session bus can call as well -- the command line itself does,
 * for a scrolling capture with no rectangle. So the extension holds a copy of the switch,
 * `app-api-enabled` in its own schema, which the app keeps in step whenever it runs and
 * whenever the switch changes, as it keeps `app-gif-defaults` (D125). A copy in the schema
 * rather than a value told over the bus, because it is still right after a logout, before
 * the app has run at all.
 *
 * While it is off, the methods that start something for whoever calls them refuse every
 * caller but the app. The app's own calls are the app's to judge, and it has already
 * judged them; the extension's own shortcuts and panel menu are not D-Bus calls at all.
 * Not a security boundary -- any process of the user's can change a setting -- but a
 * switch that does what its label says.
 */

/** What a method of the shell interface is, for the switch. */
export type MethodKind =
    /** Starts something for whoever calls it, so the switch can turn an outsider away. */
    | 'entry'
    /**
     * The app's own: already refused to anyone but the app, bound to a handle only the
     * app was given, or acting only on the app's own windows and indicators.
     */
    | 'plumbing'
    /** Answers a question and changes nothing. */
    | 'read';

/**
 * Every method `dbus.ts` declares, and what it is. A method added there without a line
 * here fails `externalControl.test.ts`, so a new way in is decided on rather than missed.
 */
export const METHOD_KINDS: Readonly<Record<string, MethodKind>> = {
    // A capture, the pipette (which reads the screen), the clipboard, the desktop icons:
    // what the command line and the links do, and what the switch is there to stop.
    BeginCapture: 'entry',
    PickColor: 'entry',
    SetClipboardImage: 'entry',
    SetClipboardText: 'entry',
    ToggleDesktopIcons: 'entry',

    // The app's alone already (`callerIsTheApp`).
    SetSpool: 'plumbing',
    GetSettings: 'plumbing',
    SetSetting: 'plumbing',
    ResetSetting: 'plumbing',
    GetKeybindings: 'plumbing',
    GetWallpaper: 'plumbing',
    ReadClipboardImage: 'plumbing',
    GetPetPacks: 'plumbing',
    OpenPetFolder: 'plumbing',
    StartScrollAssist: 'plumbing',
    // A handle, which only the caller that started the work was told.
    CancelCapture: 'plumbing',
    GrabFrame: 'plumbing',
    TouchScrollAssist: 'plumbing',
    EndScrollAssist: 'plumbing',
    // The app's own windows only (`isAppWindow`), and the indicators of its own work.
    PlaceWindow: 'plumbing',
    MoveWindowBy: 'plumbing',
    SetWindowShadow: 'plumbing',
    FocusWindow: 'plumbing',
    ShowScrollFrame: 'plumbing',
    ShowRecordingFrame: 'plumbing',
    SetRecordingState: 'plumbing',
    SetUpdateOffered: 'plumbing',
    PlaySound: 'plumbing',

    Version: 'read',
    GetMonitors: 'read',
    GetLog: 'read',
};

/** The D-Bus error a refused call is answered with: the app's own for `api-enabled` (D175). */
export const DISABLED_ERROR = 'io.github.odrakirmusic.OctoSnap.Error.Disabled';

/** The message that goes with it, naming the switch and where it is. */
export const DISABLED_MESSAGE =
    'the command line and octosnap:// links are turned off in OctoSnap\'s Settings > Advanced';

/**
 * Whether a call may go ahead: always while the switch is on, and otherwise only for the
 * app. `isTheApp` is asked only when the switch is off, so that while it is on -- the
 * default -- a call costs no more than it ever did.
 */
export function mayCall(enabled: boolean, isTheApp: () => boolean): boolean {
    return enabled || isTheApp();
}
