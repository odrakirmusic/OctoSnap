// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from 'vitest';

vi.mock('gi://GObject', () => ({ default: { registerClass: <T>(subclass: T) => subclass } }));
vi.mock('gi://Clutter', () => ({
    default: {
        Actor: class {
            reactive = false;
            constructor(properties: { reactive: boolean }) {
                this.reactive = properties.reactive;
            }
            set_content_scaling_filters() {}
            set_content_gravity() {}
        },
        ActorBox: class {},
        ScalingFilter: {},
        ContentGravity: {},
    },
}));
vi.mock('../shellCompat.js', () => ({ imageContent: () => ({}) }));

const { PetSprite } = await import('./sprite.js');

/** How many boxes a pick of a sprite with two drawn rectangles reports. */
function picked(reactive: boolean): number {
    const sprite = new PetSprite('octosnap-pet-test');
    sprite._frame = { content: {} as never, width: 4, height: 4, rects: [{ x: 0, y: 0, w: 2, h: 1 }, { x: 1, y: 2, w: 1, h: 2 }] };
    sprite.reactive = reactive;
    let boxes = 0;
    Object.assign(sprite, { pick_box: () => boxes++ });
    sprite.vfunc_pick({} as never);
    return boxes;
}

describe("a pet sprite's pick", () => {
    it('is its drawn rectangles', () => {
        expect(picked(true)).toBe(2);
    });

    it('is nothing while it is not reactive, so the press reaches what is under it', () => {
        expect(picked(false)).toBe(0);
    });
});
