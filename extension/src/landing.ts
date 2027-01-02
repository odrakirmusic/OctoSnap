// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * How a window gets to its place, and how it appears to.
 *
 * Nearly always by one `move_frame`. The exception is a window that goes to a monitor of
 * another scale in the layout where the stage has the monitors' pixels (`layout.ts`, D226),
 * since it is another size on the stage there. GNOME 46 and 47 count it at that size at once.
 * 48 to 50 draw it so, and go on counting with the size it had, twice the window or half of
 * it, until it answers for a size it is asked for; and they hold it on the screen by that one.
 * So it is taken over to the other monitor first, then asked for the size it has there, and
 * is at its place once it has answered.
 *
 * The answer carries the place that was asked for with it, however old that is. A card is
 * moved again while an answer is still on its way, when the next capture comes or the pointer
 * goes back, and the answer then takes it where it was to be before. Mutter has no way to ask
 * whether one is out. So a window is watched for a while, and put back. It is the user's while
 * they have it in hand, and its place is where they let go of it, or sent it with a key. That
 * moves it in the middle of handling their event, which no answer does; or on 49 and 50, where
 * Mutter can ask the app about a key's size first, with an answer that takes it where it was not
 * asked to be.
 */

import Clutter from 'gi://Clutter';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';

import { allMonitors } from './capture.js';
import { isAlive, isAppWindow, isAskedFor } from './cards.js';
import { monitorOfWindow } from './layout.js';
import type { Rect, Size } from './place.js';
import { settleFor } from './settle.js';

/**
 * How long a window may take to answer for its size on a monitor of another scale. That is a
 * frame or two, but the card that goes along is asked while the app draws the new one, whose
 * first frame took 400 ms in a nested shell. One that is seen nowhere draws no frames and does
 * not answer.
 */
const ANSWER_WAIT_MS = 2000;

/** How long it is watched after that, or after it has arrived. */
const WATCH_MS = 3000;

/** How often one is put back. Nothing known takes more than two, and a window must not be fought
 * over for ever. */
const MOST_TRIES = 6;

/** How finely a first stop is looked for on a monitor that cannot hold the whole window. */
const SPOTS = 8;

/** Not one of GNOME's rectangles, as `Rect` is not (`place.ts`). */
interface Place {
    x: number;
    y: number;
    copy?: never;
}

/** Where a window is to be on the stage. */
export interface Goal {
    at: Rect;
    /** How large it is in the app's pixels, which is the same on every monitor. */
    own: Size;
    /** How long it takes to slide there; 0 for not at all. */
    slideMs: number;
    /** As the user's own move, which may lie past an edge. */
    user?: boolean;
    /**
     * The monitor it is on there, if its place does not tell (`spotOn`). Mutter keeps a window on the
     * one it came from until its middle is over the edge at both sizes, so one that stands where
     * the user has put it is on `'its own'`, whichever Mutter has it on.
     */
    on?: number | 'its own' | undefined;
}

/** What ends a move, one of which is called, once. */
export interface LandingEnds {
    /** The window is at `place` on the stage, or will be as soon as the app answers. */
    landed(place: Rect): void;
    gone(): void;
    /** The extension was turned off before the window had answered. */
    stopped(): void;
}

/**
 * Whether Mutter counts a window at another size than it draws it.
 *
 * What the app places draws no shadow round itself, and begins where its picture does. The
 * editor's picture has its shadow in it and begins outside the window: it is larger, and not
 * miscounted.
 */
export function miscounted(window: Meta.Window): boolean {
    const counted = window.get_frame_rect();
    const drawn = window.get_buffer_rect();
    if (Math.abs(counted.x - drawn.x) > 1 || Math.abs(counted.y - drawn.y) > 1) return false;
    return Math.abs(counted.width - drawn.width) > 1 || Math.abs(counted.height - drawn.height) > 1;
}

/** A window as it stands on the stage: where Mutter has it, and as large as it draws it. */
export function standing(window: Meta.Window): Rect {
    const { x, y } = window.get_frame_rect();
    const { width, height } = miscounted(window) ? window.get_buffer_rect() : window.get_frame_rect();
    return { x, y, width, height };
}

/**
 * Makes a window that has just been moved appear to slide there.
 *
 * `spec/04` §5: "New card pushes existing cards away from the corner with a 200 ms
 * ease-out slide. Closing a card collapses the gap with the same animation."
 *
 * The window is moved first and only its **actor** is animated, which is the shell's own
 * idiom for this: the real window is immediately where it belongs -- correct for input,
 * stacking and anyone asking where it is -- and only the picture of it catches up. The
 * alternative, easing `move_frame` itself, would be a real reconfigure per frame.
 *
 * This is also why the animation lives here rather than in the app. `docs/decisions.md`
 * D31 concluded that a card can only animate inside its own 16 pt shadow band, and that
 * is true *of the app*: a GTK widget cannot draw outside its window. The compositor has
 * no such limit -- the actor is on the stage, not in the window -- so a card falling a
 * whole card-height is free here and impossible there. D44.
 *
 * A move long enough settles into its place, a few pixels past it and back (D201,
 * `settle.ts`), as the reference app's cards were measured to. The way back is chained on
 * completion, so a move that interrupts this one takes over without a settle left running.
 */
function slideActor(window: Meta.Window, from: Place, durationMs: number): void {
    const actor = window.get_compositor_private<Meta.WindowActor>();
    if (actor === null) return;

    const landed = window.get_frame_rect();
    const dx = from.x - landed.x;
    const dy = from.y - landed.y;
    // Nothing moved, or it moved so little that a 200 ms slide would read as a stutter.
    if (Math.abs(dx) < 2 && Math.abs(dy) < 2) return;

    // Where Mutter draws it, and not where the actor is: one that waited for its size on
    // another monitor is still drawn where it was.
    const { x: placeX, y: placeY } = window.get_buffer_rect();
    actor.set_position(placeX + dx, placeY + dy);
    const settle = settleFor(-dx, -dy, durationMs);
    if (settle === null) {
        actor.ease({
            x: placeX,
            y: placeY,
            duration: durationMs,
            mode: Clutter.AnimationMode.EASE_OUT_CUBIC,
        });
        return;
    }
    actor.ease({
        x: placeX + settle.pastX,
        y: placeY + settle.pastY,
        duration: settle.outMs,
        mode: Clutter.AnimationMode.EASE_OUT_CUBIC,
        onComplete: () => {
            // A card closed on the way there has no actor to bring back.
            if (window.get_compositor_private() !== actor) return;
            actor.ease({
                x: placeX,
                y: placeY,
                duration: settle.backMs,
                mode: Clutter.AnimationMode.EASE_IN_OUT_QUAD,
            });
        },
    });
}

/** Draws a window with its frame at `place`, wherever it is, until Mutter or a slide moves it. */
function drawAt(window: Meta.Window, place: Place): void {
    const actor = window.get_compositor_private<Meta.WindowActor>();
    if (actor === null) return;
    // A slide that is still on would go on to where it was going.
    actor.remove_transition('x');
    actor.remove_transition('y');
    const frame = window.get_frame_rect();
    const drawn = window.get_buffer_rect();
    actor.set_position(drawn.x + place.x - frame.x, drawn.y + place.y - frame.y);
}

/** Whether a window is to be on a monitor that its place does not tell, and is on another one. */
function isAstray(window: Meta.Window, { on }: Goal): boolean {
    return typeof on === 'number' && on !== window.get_monitor();
}

/** One window on its way to a monitor of another scale, and for a while after that. */
class Landing {
    readonly #window: Meta.Window;
    readonly #onOver: () => void;
    #goal: Goal;
    /** `null` once one of them has been called. */
    #ends: LandingEnds | null = null;
    /** Where it was, and is drawn until it slides. `null` when it is drawn where it is. */
    #from: Place | null = null;
    /** What was seen of it when it was last asked, and what for. */
    #seen = '';
    #asked = '';
    #tries = 0;
    #handlers: number[];
    #timer = 0;
    #looking = false;
    #over = false;
    /** Every place it was asked to, which are where an answer can take it. */
    readonly #askedTo: (Rect & { monitor: number })[] = [];
    /** Whether Mutter can have asked it as well, as it does when the monitors change. */
    readonly #askedByMutter: boolean;
    /** Whether it has been taken back from the user's hand, and is not on its way anywhere since. */
    #takenBack = false;
    /** Whether it has got to its place, and is only watched from here on. */
    #there = false;
    /** Whether the user has it in hand. */
    #held = false;
    /** Whether they have sent it somewhere since it was last looked at. */
    #sent = false;
    /**
     * Whether the app has given it another size meanwhile. It draws that unasked, which looks like
     * the answer to what it was last asked for, and the one to something older is still to come.
     */
    #redrawn = false;

    constructor(window: Meta.Window, goal: Goal, askedByMutter: boolean, onOver: () => void) {
        this.#window = window;
        this.#goal = goal;
        this.#askedByMutter = askedByMutter;
        this.#onOver = onOver;
        this.#handlers = [
            window.connect('size-changed', () => this.#moved()),
            window.connect('position-changed', () => this.#moved()),
            window.connect('unmanaged', () => this.#end(ends => ends.gone())),
        ];
    }

    /** Where it is, or where it goes if it is not there yet. */
    get at(): Rect {
        return this.#there || this.#held ? standing(this.#window) : this.#goal.at;
    }

    /** The monitor it is on there. */
    get on(): number {
        return this.#there || this.#held ? this.#window.get_monitor() : this.#monitorThere(allMonitors());
    }

    /** It has another size. That does not take it out of the user's hand. */
    resized(own: Size): void {
        this.#expect(own);
        this.#goal = { ...this.#goal, own };
    }

    /** The last call is the one that holds, and an earlier one is told where the window goes now. */
    go(goal: Goal, ends: LandingEnds): void {
        const before = this.#ends;
        this.#takenBack = false;
        this.#expect(goal.own);
        this.#goal = goal;
        this.#ends = ends;
        this.#tries = 0;
        this.#there = false;
        before?.landed(goal.at);
        this.#from ??= standing(this.#window);
        this.#wait(ANSWER_WAIT_MS);
        this.#look(true);
    }

    /** The user takes it, from wherever it is by now. */
    take(): void {
        this.#held = true;
        this.#from = null;
        this.#drawWhereItIs();
        const ends = this.#ends;
        this.#ends = null;
        ends?.landed(standing(this.#window));
    }

    /**
     * They let go of it. An answer can still be out that takes it where it was to be before, and
     * it may be on a monitor of another scale now. `back` is where it was before, if that is
     * where it goes.
     */
    drop(back: Goal | null): void {
        this.#held = false;
        // A window that closes in the user's hand is let go of after Mutter has let go of it (D49).
        if (!isAlive(this.#window)) return;
        this.#settleHere();
        if (back !== null) {
            // Mutter has asked it to stay, which can be answered after what is asked for now.
            this.#takenBack = true;
            this.#goal = { ...back, own: this.#goal.own };
        }
        this.#look(true);
    }

    /** Leaves the window to whoever moves it now. */
    leave(): void {
        this.#end(ends => ends.landed(standing(this.#window)));
    }

    /** Leaves it where it is. */
    forget(): void {
        this.#drawWhereItIs();
        this.leave();
    }

    stop(): void {
        this.#drawWhereItIs();
        this.#end(ends => ends.stopped());
    }

    /** For when nobody puts it back any more, slide or no slide. */
    #drawWhereItIs(): void {
        if (isAlive(this.#window)) drawAt(this.#window, standing(this.#window));
    }

    #expect({ width, height }: Size): void {
        const unit = allMonitors()[this.#window.get_monitor()]?.unit ?? 1;
        const drawn = standing(this.#window);
        if (Math.round(drawn.width / unit) !== width || Math.round(drawn.height / unit) !== height) this.#redrawn = true;
    }

    /** Takes where it stands for its place, since somebody else has put it there. */
    #settleHere(): void {
        this.#goal = {
            at: standing(this.#window),
            own: this.#goal.own,
            slideMs: 0,
            user: true,
            on: 'its own',
        };
        this.#tries = 0;
        this.#wait(WATCH_MS);
    }

    /**
     * Looks at it off the signal, which comes in the middle of Mutter's own move; and before the
     * next frame, so that a place it is not to be at is not seen.
     */
    #moved(): void {
        this.#sent ||= (Clutter.get_current_event() as Clutter.Event | null) !== null;
        if (this.#looking) return;
        this.#looking = true;
        global.compositor.get_laters().add(Meta.LaterType.BEFORE_REDRAW, () => {
            this.#looking = false;
            if (!this.#over && isAlive(this.#window)) this.#look(false);
            return GLib.SOURCE_REMOVE;
        });
    }

    #look(called: boolean): void {
        if (!called && (this.#held || this.#now() === this.#seen)) return;
        if (!called) this.#forgetAnswered();
        // The user's doing, or that of somebody else who has nothing to do with this.
        if (!called && (this.#sent || !this.#isAnswer())) this.#settleHere();
        if (this.#sized() ? this.#atPlace() : this.#ask()) this.#arrived();
        // Its own moves are made here, and can be in the middle of an event too: a drag's end.
        this.#sent = false;
    }

    /**
     * Whether an answer can have taken it where it is now. Mutter may have held it beside the place it
     * was asked to, and counts it on another monitor than that is on if it has its size from a third.
     */
    #isAnswer(): boolean {
        if (this.#askedByMutter || this.#takenBack) return true;
        const { x, y } = this.#window.get_frame_rect();
        const monitor = this.#window.get_monitor();
        return this.#askedTo.some(to => to.monitor === monitor || (to.x === x && to.y === y));
    }

    /**
     * Answers come in the order of what was asked, so with the one that it has given now the older ones
     * are done with. A pin sent to the other monitor by key, back and over again is no answer then.
     */
    #forgetAnswered(): void {
        if (this.#redrawn) return;
        const { x, y, width, height } = this.#window.get_frame_rect();
        const given = this.#askedTo.findIndex(to => to.x === x && to.y === y && to.width === width && to.height === height);
        if (given > 0) this.#askedTo.splice(0, given);
    }

    /** Whether it is on a monitor of the scale it is to have, and counted at the size it has there. */
    #sized(): boolean {
        const monitors = allMonitors();
        const there = monitors[this.#monitorThere(monitors)];
        if (isAstray(this.#window, this.#goal)) return false;
        return monitors[this.#window.get_monitor()]?.unit === there?.unit && !miscounted(this.#window);
    }

    /** Puts a window that has its size to its place. Mutter may hold it beside that, at an edge. */
    #atPlace(): boolean {
        const { at, own, user, on } = this.#goal;
        const monitors = allMonitors();
        const there = this.#monitorThere(monitors);
        const unit = monitors[there]?.unit ?? 1;
        this.#askedTo.push({ x: at.x, y: at.y, width: own.width * unit, height: own.height * unit, monitor: there });
        const { x, y } = this.#window.get_frame_rect();
        if ((x !== at.x || y !== at.y) && this.#tries < MOST_TRIES) {
            this.#tries++;
            this.#window.move_frame(user ?? false, at.x, at.y);
            // An answer had taken it to another monitor than it is on where the user has put it.
            if (on === 'its own' && !this.#sized()) return this.#ask();
        }
        this.#seen = this.#now();
        return true;
    }

    /** Takes it over and asks for its size. Answers whether it has that already, as on 46 and 47. */
    #ask(): boolean {
        if (this.#tries >= MOST_TRIES) return false;
        this.#tries++;
        const { at, own, user, slideMs } = this.#goal;
        const monitors = allMonitors();
        const there = this.#monitorThere(monitors);
        const unit = monitors[there]?.unit ?? 1;
        const size = { width: own.width * unit, height: own.height * unit };
        this.#askedTo.push({ x: at.x, y: at.y, ...size, monitor: there });
        if (monitors[this.#window.get_monitor()]?.unit !== unit || isAstray(this.#window, this.#goal)) {
            const { x, y } = this.#besides({ ...at, ...size }, there, monitors.map(({ rect }) => rect));
            this.#window.move_frame(true, x, y);
        }
        const { width, height } = size;
        const asked = [at.x, at.y, width, height].join();
        // 49 and 50 do not send what equals the last thing they sent, answered or not. Whose
        // move it is counts in that.
        if (asked === this.#asked) this.#window.move_resize_frame(!user, at.x, at.y, width, height);
        this.#window.move_resize_frame(user ?? false, at.x, at.y, width, height);
        this.#asked = asked;
        this.#seen = this.#now();
        if (this.#sized()) return this.#atPlace();
        // An app that is busy takes some frames to answer. A card that is to slide would be there and
        // back in them, and one that is not is drawn where it is going to be.
        if (this.#from !== null) drawAt(this.#window, slideMs > 0 ? this.#from : at);
        return false;
    }

    /** The monitor of its place, and the one it is on if the place is on none any more. */
    #monitorThere(monitors: readonly { rect: Rect }[]): number {
        const { at, on } = this.#goal;
        const own = this.#window.get_monitor();
        return on === 'its own' ? own : on ?? monitorOfWindow(at, monitors.map(({ rect }) => rect)) ?? own;
    }

    /**
     * Where to take it first: as near to its place as the monitor holds it, if it is that monitor's
     * then, both at the size Mutter counts now and at the one it will have. Without both it
     * stays the other monitor's, and a large pin stayed twice as large across the two. One
     * that is larger than the monitor goes past an edge or two of it then, for the frame or two
     * until it has answered.
     */
    #besides(at: Rect, there: number, monitors: readonly Rect[]): Place {
        const on = monitors[there];
        if (on === undefined) return at;
        const { width, height } = this.#window.get_frame_rect();
        const spareX = on.width - width;
        const spareY = on.height - height;
        const near = {
            x: Math.max(on.x, Math.min(at.x, on.x + spareX)),
            y: Math.max(on.y, Math.min(at.y, on.y + spareY)),
        };
        const held = (spot: Place): boolean =>
            [{ width, height }, { width: at.width, height: at.height }]
                .every(size => monitorOfWindow({ ...spot, ...size }, monitors) === there);
        if (held(near)) return near;
        for (let across = 0; across <= SPOTS; across++) {
            for (let down = 0; down <= SPOTS; down++) {
                const spot = {
                    x: on.x + Math.round((spareX * across) / SPOTS),
                    y: on.y + Math.round((spareY * down) / SPOTS),
                };
                if (held(spot)) return spot;
            }
        }
        return near;
    }

    #arrived(): void {
        this.#there = true;
        const ends = this.#ends;
        if (ends === null) return;
        this.#ends = null;
        this.#wait(WATCH_MS);
        const from = this.#from;
        this.#from = null;
        const place = standing(this.#window);
        if (from !== null) {
            drawAt(this.#window, place);
            if (this.#goal.slideMs > 0) slideActor(this.#window, from, this.#goal.slideMs);
        }
        ends.landed(place);
    }

    /**
     * It has not answered. It is next to its place, and the answer takes it there when it comes;
     * moving it now would only have Mutter hold it off an edge by the wrong size.
     */
    #late(): void {
        const ends = this.#ends;
        this.#ends = null;
        this.#from = null;
        this.#drawWhereItIs();
        ends?.landed(this.#goal.at);
    }

    #wait(ms: number): void {
        if (this.#timer !== 0) GLib.source_remove(this.#timer);
        this.#timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
            this.#timer = 0;
            if (this.#ends === null) {
                this.#end(() => {});
            } else {
                this.#wait(WATCH_MS);
                this.#late();
            }
            return GLib.SOURCE_REMOVE;
        });
    }

    #end(how: (ends: LandingEnds) => void): void {
        if (this.#over) return;
        this.#over = true;
        if (this.#timer !== 0) GLib.source_remove(this.#timer);
        this.#timer = 0;
        for (const id of this.#handlers) this.#window.disconnect(id);
        this.#handlers = [];
        this.#onOver();
        const ends = this.#ends;
        this.#ends = null;
        if (ends !== null) how(ends);
    }

    #now(): string {
        const frame = this.#window.get_frame_rect();
        const drawn = this.#window.get_buffer_rect();
        return [frame.x, frame.y, frame.width, frame.height, drawn.width, drawn.height].join();
    }
}

/** For a move nobody is waiting for. */
const NOBODY: LandingEnds = { landed() {}, gone() {}, stopped() {} };

/** Every window on its way, and those that have just arrived. */
export class Landings {
    #landings = new Map<Meta.Window, Landing>();
    #grabs: number[];
    /** The card, pin or pill that the user has in hand, and how it was when they took it. */
    #hand: { window: Meta.Window; was: Goal } | null = null;
    /**
     * Until when Mutter can still be waiting for the windows' sizes after a change of the monitors,
     * and whether those had more than one unit before it.
     */
    #askedUntil = 0;
    #turning = false;

    constructor() {
        this.#grabs = [
            global.display.connect('grab-op-begin', (_display, window) => {
                // An editor or Settings is GNOME's, which also tiles and maximizes it.
                this.#hand = isAppWindow(window) && !isAskedFor(window)
                    ? { window, was: { ...this.asItIs(window), on: this.monitorOf(window) } }
                    : null;
                this.#landings.get(window)?.take();
            }),
            global.display.connect('grab-op-end', (_display, window) => {
                const back = this.#hand?.window === window && endedByEsc() ? this.#hand.was : null;
                this.#hand = null;
                this.#dropped(window, back);
            }),
        ];
    }

    /**
     * The user has let go of a window. Esc takes it back where it was, which is `back`. Mutter sees to
     * that itself, but asks for the size that the window had there as well. On a monitor of
     * another scale that is none it may have, and Mutter then leaves it where it was let go, and
     * asks it to be there.
     */
    #dropped(window: Meta.Window, back: Goal | null): void {
        let landing = this.#landings.get(window);
        if (landing === undefined && back !== null && isAlive(window) && this.#turns(window, back)) {
            landing = this.#follow(window, back);
        }
        landing?.drop(back);
    }

    #follow(window: Meta.Window, goal: Goal): Landing {
        const landing = new Landing(window, goal, this.#mutterAsks(), () => this.#landings.delete(window));
        this.#landings.set(window, landing);
        return landing;
    }

    /** Moves a window to where it is to be. */
    place(window: Meta.Window, goal: Goal, ends: LandingEnds | null): void {
        const landing = this.#landings.get(window);
        // One that the user has in hand stays there, and the app hears where that is. It was
        // pulled away from the pointer, until the next motion or a few times over.
        if (this.#hand?.window === window && global.display.is_grabbed()) {
            landing?.resized(goal.own);
            ends?.landed(standing(window));
            return;
        }
        if (landing === undefined && !this.#turns(window, goal)) {
            const before = standing(window);
            // `user_op: false` -- this is the application placing its own furniture, not the
            // user dragging a window, and the flag does not lift the clamp anyway.
            window.move_frame(goal.user ?? false, goal.at.x, goal.at.y);
            const landed = standing(window);
            if (goal.slideMs > 0) slideActor(window, before, goal.slideMs);
            else drawAt(window, landed);
            ends?.landed(landed);
            return;
        }
        (landing ?? this.#follow(window, goal)).go(goal, ends ?? NOBODY);
    }

    /** Whether a window is on its way, or has only just arrived. */
    has(window: Meta.Window): boolean {
        return this.#landings.has(window);
    }

    /** Where a window is on the stage, or is on its way to. */
    placeOf(window: Meta.Window): Rect {
        return this.#landings.get(window)?.at ?? standing(window);
    }

    /** The monitor it is on there. */
    monitorOf(window: Meta.Window): number {
        return this.#landings.get(window)?.on ?? window.get_monitor();
    }

    /** A window as it stands, where the user or Mutter has put it. */
    asItIs(window: Meta.Window): Goal {
        const at = this.placeOf(window);
        const unit = allMonitors()[this.monitorOf(window)]?.unit ?? 1;
        const own = { width: Math.round(at.width / unit), height: Math.round(at.height / unit) };
        return { at, own, slideMs: 0, user: true, on: 'its own' };
    }

    /** Somebody else moves it from here on. */
    leave(window: Meta.Window): void {
        this.#landings.get(window)?.leave();
    }

    /**
     * The monitors are others now, and Mutter has moved the windows along. A slide would go on to
     * where the window was going before, and leave its picture there.
     */
    forget(): void {
        for (const landing of [...this.#landings.values()]) landing.forget();
        for (const actor of global.get_window_actors()) {
            const window = actor.meta_window;
            if (window === null || !isAppWindow(window)) continue;
            if (actor.get_transition('x') !== null || actor.get_transition('y') !== null) drawAt(window, standing(window));
        }
        if (this.#turning || turning()) this.#askedUntil = GLib.get_monotonic_time() + WATCH_MS * 1000;
        this.#turning = turning();
    }

    destroy(): void {
        for (const id of this.#grabs) global.display.disconnect(id);
        this.#grabs = [];
        this.#hand = null;
        for (const landing of [...this.#landings.values()]) landing.stop();
    }

    /**
     * Whether a window is another size on the stage at `at` than Mutter counts it at. One that
     * Mutter took to another monitor itself, when its own went or changed its scale, is too, and
     * for a while after that any can be taken back by its answer.
     */
    #turns(window: Meta.Window, goal: Goal): boolean {
        const { at, on } = goal;
        if (miscounted(window) || isAstray(window, goal)) return true;
        this.#turning ||= turning();
        if (this.#mutterAsks()) return true;
        const monitors = allMonitors();
        const own = window.get_monitor();
        const there = monitors[on === 'its own' ? own : on ?? monitorOfWindow(at, monitors.map(({ rect }) => rect)) ?? -1];
        const here = monitors[own];
        return here !== undefined && there !== undefined && here.unit !== there.unit;
    }

    #mutterAsks(): boolean {
        return this.#askedUntil > GLib.get_monotonic_time();
    }
}

/** Whether it is a press of Esc that is being handled, which ends a drag and takes it back. */
function endedByEsc(): boolean {
    const event = Clutter.get_current_event() as Clutter.Event | null;
    return event?.type() === Clutter.EventType.KEY_PRESS && event.get_key_symbol() === Clutter.KEY_Escape;
}

/** Whether a window can have another size on one monitor than on another. */
function turning(): boolean {
    return allMonitors().some(({ unit }) => unit !== 1);
}
