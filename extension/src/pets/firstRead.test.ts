// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from 'vitest';

import { FIRST_READ_WAIT_MS, FirstRead } from './firstRead.js';

/** A wait with a timer the test runs by hand, and what happened to it. */
function setup() {
    const seen = { begun: 0, late: 0, stopped: 0, ms: 0 };
    let fire: (() => void) | null = null;
    const read = new FirstRead(
        (ms, then) => {
            seen.ms = ms;
            fire = then;
            return () => {
                seen.stopped++;
                fire = null;
            };
        },
        () => seen.late++,
    );
    const begin = () => seen.begun++;
    return { read, seen, begin, timeOut: () => fire?.() };
}

/** Whether a promise has resolved by the time the microtasks queued so far have run. */
async function resolved(promise: Promise<void> | null): Promise<boolean> {
    let done = false;
    void promise?.then(() => {
        done = true;
    });
    await Promise.resolve();
    await Promise.resolve();
    return done;
}

describe('the wait for the first reading', () => {
    it('begins the reading once, however many wait', async () => {
        const { read, seen, begin } = setup();
        const first = read.wait(begin);
        expect(read.wait(begin)).toBe(first);
        expect(seen.begun).toBe(1);
        expect(seen.ms).toBe(FIRST_READ_WAIT_MS);
        expect(await resolved(first)).toBe(false);
    });

    it('ends when the reading is done, and nobody waits from then on', async () => {
        const { read, seen, begin } = setup();
        const wait = read.wait(begin);
        read.done();
        expect(await resolved(wait)).toBe(true);
        expect(seen.stopped).toBe(1);
        expect(read.wait(begin)).toBeNull();
        expect(seen.begun).toBe(1);
    });

    it('is not waited for when the reading was done unasked', () => {
        const { read, seen, begin } = setup();
        read.done();
        expect(read.wait(begin)).toBeNull();
        expect(seen.begun).toBe(0);
    });

    it('gives up on a reading that takes too long, and says so', async () => {
        const { read, seen, begin, timeOut } = setup();
        const wait = read.wait(begin);
        timeOut();
        expect(await resolved(wait)).toBe(true);
        expect(seen.late).toBe(1);
        // Still not read, so still not `null`, but nobody is kept waiting again.
        expect(await resolved(read.wait(begin))).toBe(true);
        expect(seen.begun).toBe(1);
        read.done();
        expect(read.wait(begin)).toBeNull();
        expect(seen.stopped).toBe(0);
    });

    it('lets everyone go on reset, and begins again for the next who asks', async () => {
        const { read, seen, begin } = setup();
        const wait = read.wait(begin);
        read.reset();
        expect(await resolved(wait)).toBe(true);
        expect(seen.stopped).toBe(1);
        expect(seen.late).toBe(0);
        read.done();
        read.reset();
        expect(read.isDone).toBe(false);
        expect(await resolved(read.wait(begin))).toBe(false);
        expect(seen.begun).toBe(2);
    });
});
