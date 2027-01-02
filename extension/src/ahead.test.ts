// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from 'vitest';

import {
    AheadPlan,
    MOST_BEGUN,
    type Next,
    SETTLE_AGAIN_MS,
    SETTLE_MS,
    type Selecting,
    WORTH_PX,
} from './ahead.js';

const SCREEN = { x: 0, y: 0, width: 1920, height: 1200 };
const DRAWN = { x: 100, y: 100, width: 1200, height: 800 };

function selecting(change: Partial<Selecting> = {}): Selecting {
    return { rect: DRAWN, scale: 1, cursor: false, mode: 'area', whole: false, restored: false, ...change };
}

/** The plan's answer to `what`, left alone from 0 for as long as any wait asks. */
function leftAlone(plan: AheadPlan, what: Selecting): Next {
    plan.changed(what, 0);
    return plan.next(SETTLE_AGAIN_MS, false);
}

/** Begins whatever the plan asks for at `now`, as the overlay does. */
function begin(plan: AheadPlan, now: number): void {
    const next = plan.next(now, false);
    expect(next.kind).toBe('begin');
    if (next.kind === 'begin') plan.began(next.picture);
}

describe('encoding a selection before it is confirmed', () => {
    it('begins once the selection has been left alone, and the capture takes it', () => {
        const plan = new AheadPlan();
        plan.changed(selecting(), 1000);
        expect(plan.next(1000, false)).toEqual({ kind: 'wait', ms: SETTLE_MS });
        expect(plan.next(1000 + SETTLE_MS - 1, false)).toEqual({ kind: 'wait', ms: 1 });
        expect(plan.next(1000 + SETTLE_MS, false)).toEqual({
            kind: 'begin',
            picture: { rect: DRAWN, scale: 1, cursor: false },
        });
        begin(plan, 1000 + SETTLE_MS);
        // Nothing more to do for it, encoded or not.
        expect(plan.next(5000, true).kind).toBe('nothing');
        expect(plan.next(5000, false).kind).toBe('nothing');
        expect(plan.takes(selecting())).toBe(true);
    });

    it('waits from the last change, and not from a redraw that changed nothing', () => {
        const plan = new AheadPlan();
        plan.changed(selecting(), 0);
        plan.changed(selecting({ rect: { ...DRAWN, x: 101 } }), 200);
        plan.changed(selecting({ rect: { ...DRAWN, x: 101 } }), 400);
        expect(plan.next(400, false)).toEqual({ kind: 'wait', ms: 50 });
        expect(plan.next(450, false).kind).toBe('begin');
    });

    it('is no use to a capture confirmed before it settled', () => {
        const plan = new AheadPlan();
        plan.changed(selecting(), 0);
        expect(plan.takes(selecting())).toBe(false);
    });

    it('is not taken once the selection has moved, and waits longer to begin again', () => {
        const plan = new AheadPlan();
        plan.changed(selecting(), 0);
        begin(plan, SETTLE_MS);
        const moved = selecting({ rect: { ...DRAWN, y: 110 } });
        plan.changed(moved, 2000);
        expect(plan.takes(moved)).toBe(false);
        expect(plan.next(2000 + SETTLE_MS, false)).toEqual({ kind: 'wait', ms: SETTLE_AGAIN_MS - SETTLE_MS });
        begin(plan, 2000 + SETTLE_AGAIN_MS);
        expect(plan.takes(moved)).toBe(true);
        expect(plan.takes(selecting())).toBe(false);
    });

    it('begins nothing behind a stale encode, and the capture does not take that one', () => {
        const plan = new AheadPlan();
        plan.changed(selecting(), 0);
        begin(plan, SETTLE_MS);
        const moved = selecting({ rect: { ...DRAWN, width: 1300 } });
        plan.changed(moved, 300);
        // Still running, however long the new selection has been left alone.
        expect(plan.next(300 + SETTLE_AGAIN_MS, true).kind).toBe('blocked');
        // Confirmed now, the capture makes its own.
        expect(plan.takes(moved)).toBe(false);
        // Not confirmed: the stale one ends, and the new one can begin.
        expect(plan.next(300 + SETTLE_AGAIN_MS, false).kind).toBe('begin');
    });

    it('does not begin while an earlier overlay’s encode is running', () => {
        const plan = new AheadPlan();
        plan.changed(selecting(), 0);
        expect(plan.next(SETTLE_MS, true).kind).toBe('blocked');
        expect(plan.next(SETTLE_MS, false).kind).toBe('begin');
    });

    it('reads the screen back at most twice in one overlay', () => {
        const plan = new AheadPlan();
        let now = 0;
        for (let i = 0; i < MOST_BEGUN; i++) {
            plan.changed(selecting({ rect: { ...DRAWN, x: i } }), now);
            now += SETTLE_AGAIN_MS;
            begin(plan, now);
        }
        plan.changed(selecting({ rect: { ...DRAWN, x: 50 } }), now);
        expect(plan.next(now + 60_000, false).kind).toBe('nothing');
    });

    it('does nothing while a button is held or nothing is selected', () => {
        const plan = new AheadPlan();
        plan.changed(selecting(), 0);
        plan.interrupted();
        expect(plan.next(60_000, false).kind).toBe('nothing');
        // Let go of where it was: that is a change too.
        plan.changed(selecting(), 60_000);
        expect(plan.next(60_000, false)).toEqual({ kind: 'wait', ms: SETTLE_MS });
    });

    it('keeps its picture through the click that confirms', () => {
        const plan = new AheadPlan();
        plan.changed(selecting(), 0);
        begin(plan, SETTLE_MS);
        // The press, a pixel of travel, and the release that puts the selection back.
        plan.interrupted();
        expect(plan.takes(selecting())).toBe(true);
    });

    it('asks for nothing more once the overlay was cancelled', () => {
        const plan = new AheadPlan();
        plan.changed(selecting(), 0);
        begin(plan, SETTLE_MS);
        plan.interrupted();
        expect(plan.next(60_000, false).kind).toBe('nothing');
    });

    it('leaves the capture to make its own when the encode failed', () => {
        const plan = new AheadPlan();
        plan.changed(selecting(), 0);
        begin(plan, SETTLE_MS);
        plan.failed();
        expect(plan.takes(selecting())).toBe(false);
    });

    it('encodes only for the modes that take the frozen screen', () => {
        for (const mode of ['area', 'fullscreen', 'ocr'])
            expect(leftAlone(new AheadPlan(), selecting({ mode })).kind, mode).toBe('begin');
        for (const mode of ['self-timer', 'scrolling', 'record', 'window'])
            expect(leftAlone(new AheadPlan(), selecting({ mode })).kind, mode).toBe('nothing');
    });

    it('stops when the mode changes to one that uses the live screen, and starts afresh after', () => {
        const plan = new AheadPlan();
        plan.changed(selecting(), 0);
        plan.changed(selecting({ mode: 'self-timer' }), 200);
        expect(plan.next(60_000, false).kind).toBe('nothing');
        plan.changed(selecting(), 60_000);
        expect(plan.next(60_000, false)).toEqual({ kind: 'wait', ms: SETTLE_MS });
    });

    it('takes one mode’s picture for another’s, which would be the same file', () => {
        const plan = new AheadPlan();
        plan.changed(selecting(), 0);
        begin(plan, SETTLE_MS);
        plan.changed(selecting({ mode: 'ocr' }), 2000);
        expect(plan.next(60_000, false).kind).toBe('nothing');
        expect(plan.takes(selecting({ mode: 'ocr' }))).toBe(true);
    });

    it('waits for a restored area to be touched, unless it is a whole screen', () => {
        expect(leftAlone(new AheadPlan(), selecting({ restored: true })).kind).toBe('nothing');
        expect(leftAlone(new AheadPlan(), selecting({ rect: SCREEN, restored: true, whole: true })).kind).toBe('begin');
        const plan = new AheadPlan();
        plan.changed(selecting({ restored: true }), 0);
        plan.changed(selecting({ rect: { ...DRAWN, x: 90 } }), 1000);
        expect(plan.next(1000 + SETTLE_MS, false).kind).toBe('begin');
    });

    it('leaves a selection under the limit to the capture, counting physical pixels', () => {
        const small = { x: 0, y: 0, width: 480, height: 400 };
        expect(small.width * small.height).toBeLessThan(WORTH_PX);
        expect(leftAlone(new AheadPlan(), selecting({ rect: small })).kind).toBe('nothing');
        expect(leftAlone(new AheadPlan(), selecting({ rect: small, scale: 2 })).kind).toBe('begin');
    });

    it('is another picture with the pointer in it, or at another scale', () => {
        const plan = new AheadPlan();
        plan.changed(selecting(), 0);
        begin(plan, SETTLE_MS);
        expect(plan.takes(selecting({ cursor: true }))).toBe(false);
        expect(plan.takes(selecting({ scale: 2 }))).toBe(false);
    });
});
