// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * What the shell says about its pixels (`layout.ts` has the arithmetic, D226).
 */

import Mtk from 'gi://Mtk';
import St from 'gi://St';

import type { Rect } from './place.js';

/**
 * How many pixels a picture of `rect` has for each of the stage's, or null where there is no
 * monitor. The scale a monitor's windows draw at is another number (`get_monitor_scale`), and
 * in Mutter's physical layout a different one.
 */
export function pictureScale(rect: Rect): number | null {
    const [onScreen, , , scale] = global.stage.get_capture_final_size(
        new Mtk.Rectangle({ x: rect.x, y: rect.y, width: rect.width, height: rect.height }),
    );
    return onScreen && scale > 0 ? scale : null;
}

/**
 * How many of the stage's pixels a `px` of a style is: the shell stretches the lengths in a
 * style by this, and a size set in code has to follow, or a toolbar is half as high as what
 * is in it. 1 in the logical layout. One number for the whole stage, the primary monitor's.
 */
export function interfaceScale(): number {
    const factor = St.ThemeContext.get_for_stage(global.stage).scale_factor;
    return factor > 0 ? factor : 1;
}
