// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * `isAlive`, which is the whole of the guard in `dbus.ts`'s `whenDrawable` and the
 * pointer-leave path in this file, which window is whose, and who is given the keyboard.
 *
 * `cards.ts` can be tested under Node: its `gi://Meta` import is type-only and so erased,
 * while `dbus.ts` -- where the bug in `docs/decisions.md` D49 actually lived -- imports
 * six gi modules as values and cannot be loaded here at all. `whenDrawable`'s sequencing
 * has been in `firstFrame.ts` since D193, tested in `firstFrame.test.ts`, and what is
 * checked here is the predicate it leans on.
 *
 * The interesting case is the third one. A disposed GObject is not merely a wrapper that
 * answers `null`; touching it at all is the fault being guarded against, and the stub
 * below is a proxy that throws on any access for that reason. A guard that reached into
 * the actor to decide would pass the first two cases and fail this one, which is exactly
 * the mistake the real code made.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';

import {
    CARD_TITLE_PREFIX,
    CardFocus,
    HISTORY_TITLE_PREFIX,
    PIN_TITLE_PREFIX,
    isAlive,
    isAppWindow,
    isAskedFor,
    isCard,
    isFloating,
} from './cards.js';
import { APP_BUS_NAME } from './protocol.js';

type WindowLike = Parameters<typeof isAlive>[0];

/** A window Mutter is compositing, with an actor nobody is allowed to look inside. */
function live(): WindowLike {
    const actor = new Proxy(
        {},
        {
            get(_target, prop) {
                throw new Error(`touched the actor (${String(prop)}); it may be disposed`);
            },
        },
    );
    return { get_compositor_private: () => actor } as unknown as WindowLike;
}

/** A window Mutter has unmanaged: the `MetaWindow` answers, its actor is gone. */
function unmanaged(): WindowLike {
    return { get_compositor_private: () => null } as unknown as WindowLike;
}

describe('isAlive', () => {
    it('says no to a window that is not there', () => {
        expect(isAlive(null)).toBe(false);
    });

    it('says no once Mutter has unmanaged the window', () => {
        // A wait in `whenDrawable` outliving the card it was waiting for.
        expect(isAlive(unmanaged())).toBe(false);
    });

    it('says yes without touching the actor', () => {
        // Asking the actor anything is the bug: GJS logs `has been already disposed` and
        // then calls into C anyway, and neither complaint can be caught. So the question
        // has to be answerable from the window alone.
        expect(isAlive(live())).toBe(true);
    });
});

describe('the titles a floating window is recognised by', () => {
    it('tells a card from a pin, and both from an ordinary window', () => {
        const at = (title: string): WindowLike =>
            ({ get_title: () => title }) as unknown as WindowLike;

        const card = at(`${CARD_TITLE_PREFIX}01J`);
        const pin = at(`${PIN_TITLE_PREFIX}01J`);
        const other = at('Firefox');

        expect([isFloating(card), isFloating(pin), isFloating(other)]).toEqual([
            true,
            true,
            false,
        ]);
        // Only a card is a card: `spec/07` pins are floating but are not stack members.
        expect([isCard(card), isCard(pin), isCard(other)]).toEqual([true, false, false]);
    });

    it('survives a window with no title yet', () => {
        // A window can be found before it has one, and this runs on every focus change.
        const untitled = { get_title: () => null } as unknown as WindowLike;
        expect(isFloating(untitled)).toBe(false);
        expect(isCard(untitled)).toBe(false);
    });
});

describe('the windows the Shell\'s window methods will act on', () => {
    const claiming = (id: string | null) => ({ get_gtk_application_id: () => id });

    it('takes the app\'s own window, native or Flatpak', () => {
        // Both builds run the application under its bus name.
        expect(isAppWindow(claiming(APP_BUS_NAME))).toBe(true);
    });

    it('refuses another application\'s window', () => {
        // Any session-bus peer could otherwise focus or move Nautilus by its object path.
        expect(isAppWindow(claiming('org.gnome.Nautilus'))).toBe(false);
        expect(isAppWindow(claiming(`${APP_BUS_NAME}.Shell`))).toBe(false);
        expect(isAppWindow(claiming('io.github.odrakirmusic'))).toBe(false);
    });

    it('refuses a window with no application id, and one that cannot answer', () => {
        expect(isAppWindow(claiming(null))).toBe(false);
        const broken = {
            get_gtk_application_id: (): string | null => {
                throw new Error('not a GTK window');
            },
        };
        expect(isAppWindow(broken)).toBe(false);
    });
});

describe('the keyboard for a window the user asked for', () => {
    /** A window of the app's, unless told otherwise, and what was done to it. */
    function window(
        title: string | null,
        is: {
            above?: boolean; focused?: boolean; id?: string | null; program?: string;
            at?: number; workspace?: number; minimized?: boolean;
        } = {},
    ) {
        const done: string[] = [];
        // 400 wide, at `at` across: enough to lie over another one or beside it.
        const at = is.at ?? 0;
        const fake = {
            get_title: () => title,
            get_gtk_application_id: () => (is.id === undefined ? APP_BUS_NAME : is.id),
            get_wm_class: () => is.program ?? is.id ?? APP_BUS_NAME,
            get_workspace: () => is.workspace ?? 0,
            located_on_workspace: (other: number) => (is.workspace ?? 0) === other,
            showing_on_its_workspace: () => is.minimized !== true,
            get_frame_rect: () => ({ at, overlap: (other: { at: number }) => Math.abs(other.at - at) < 400 }),
            is_above: () => is.above === true,
            has_focus: () => is.focused === true,
            raise: () => done.push('raise'),
            focus: () => done.push('focus'),
        };
        return { window: fake as unknown as NonNullable<WindowLike>, done };
    }

    function give(opened: ReturnType<typeof window>, others: ReturnType<typeof window>[]): string[] {
        vi.stubGlobal('global', {
            get_current_time: () => 1,
            get_window_actors: () => [opened, ...others].map(({ window: w }) => ({ meta_window: w })),
        });
        new CardFocus().give(opened.window);
        return opened.done;
    }

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    const pin = (): ReturnType<typeof window> => window(`${PIN_TITLE_PREFIX}1`, { above: true });

    it('is given, and the window raised, when a card or a pin is kept above', () => {
        expect(give(window('Annotate'), [pin()])).toEqual(['raise', 'focus']);
        expect(give(window('Recognized Text'), [window(`${CARD_TITLE_PREFIX}1`, { above: true })])).toEqual([
            'raise',
            'focus',
        ]);
    });

    it('is left as GNOME decided when nothing of the app is kept above', () => {
        expect(give(window('Annotate'), [])).toEqual([]);
        expect(give(window('Annotate'), [window('Firefox', { above: true, id: 'org.mozilla.firefox' })])).toEqual([]);
        // A card that is not placed yet is not kept above, and has covered nothing.
        expect(give(window('Annotate'), [window(`${CARD_TITLE_PREFIX}1`)])).toEqual([]);
    });

    it('is given to the settings, whose window belongs to no application', () => {
        const settings = (): ReturnType<typeof window> => window('Settings', { id: null, program: 'octosnap-app' });
        expect(give(settings(), [pin()])).toEqual(['raise', 'focus']);
        expect(give(settings(), [])).toEqual([]);
        // Another program's, which has no id of GTK's either.
        expect(give(window('Settings', { id: null, program: 'firefox' }), [pin()])).toEqual([]);
    });

    it('is not given under a window another application keeps above', () => {
        const firefox = (is: Parameters<typeof window>[1]): ReturnType<typeof window> =>
            window('Firefox', { above: true, id: null, program: 'firefox', ...is });
        expect(give(window('Annotate'), [pin(), firefox({ at: 100 })])).toEqual([]);
        // Beside it, on another workspace, or not on the screen, it hides nothing.
        for (const is of [{ at: 400 }, { workspace: 1 }, { minimized: true }, { above: false }]) {
            expect(give(window('Annotate'), [pin(), firefox(is)])).toEqual(['raise', 'focus']);
        }
        // The recorder's is the app's own, and small.
        expect(give(window('Annotate'), [pin(), window('octosnap-recorder', { above: true })])).toEqual(['raise', 'focus']);
    });

    it('is left alone when the window has it already', () => {
        expect(give(window('Annotate', { focused: true }), [pin()])).toEqual([]);
    });

    it('is never given to what comes up without being asked for', () => {
        for (const title of [
            `${CARD_TITLE_PREFIX}2`,
            `${PIN_TITLE_PREFIX}2`,
            HISTORY_TITLE_PREFIX,
            'octosnap-recorder',
            'octosnap-scroll',
            'octosnap-reader',
            null,
        ]) {
            expect(isAskedFor(window(title).window)).toBe(false);
            expect(give(window(title), [pin()])).toEqual([]);
        }
    });

    it('is never given to another application', () => {
        expect(give(window('Annotate', { id: 'org.gnome.Nautilus' }), [pin()])).toEqual([]);
    });
});
