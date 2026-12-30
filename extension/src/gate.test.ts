// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from 'vitest';

import { OverlayGate } from './gate.js';

describe('OverlayGate', () => {
    it('is taken by one holder at a time', () => {
        const gate = new OverlayGate();
        expect(gate.held).toBe(false);
        const release = gate.take();
        expect(release).not.toBeNull();
        expect(gate.held).toBe(true);
        expect(gate.take()).toBeNull();
        release?.();
        expect(gate.held).toBe(false);
        expect(gate.take()).not.toBeNull();
    });

    it('is not given up by a holder that already let go', () => {
        const gate = new OverlayGate();
        const first = gate.take();
        first?.();
        const second = gate.take();
        expect(second).not.toBeNull();
        // The first capture's `finally`, running late: the second still has the gate.
        first?.();
        expect(gate.held).toBe(true);
        expect(gate.take()).toBeNull();
        second?.();
        expect(gate.held).toBe(false);
    });
});
