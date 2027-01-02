// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * Selection geometry for the capture overlay: `CAP-02`, specified in `spec/03` §5.1.
 *
 * **This is a deliberate mirror of `crates/core/src/selection.rs`.** The same arithmetic
 * exists twice because the overlay runs in the shell and the editor and history run in
 * the app, and both must agree about what a selection is. `spec/10` §11 asks for vitest
 * on exactly this kind of pure module; `selection.test.ts` re-runs the Rust test cases
 * with the same expected values, so a divergence fails a test rather than producing a
 * capture whose pixels do not match its label.
 *
 * Imports nothing from `gi://`, on purpose: it has to run under Node to be tested.
 *
 * Integer discipline matters here. The Rust side is `i32`, so every division truncates
 * and every ratio result is rounded. JavaScript numbers are doubles, so each of those
 * points is explicit below. Non-integer coordinates would put the selection frame on a
 * half-pixel and make the dimension label disagree with the resulting PNG.
 */

import type { Screen } from '../layout.js';
import type { Rect } from '../place.js';

export type { Rect };

export function rect(x: number, y: number, width: number, height: number): Rect {
    return { x, y, width, height };
}

export function isEmpty(r: Rect): boolean {
    return r.width <= 0 || r.height <= 0;
}

/** `spec/03` §5.1: "Click without drag (movement < 4 px)". */
export const CLICK_THRESHOLD = 4;

/** `spec/03` §4: handles are 8x8 px with a 20 px hit area, so ±10 around the centre. */
export const HANDLE_HIT_RADIUS = 10;

/** `spec/03` §5.1: arrows nudge 1 px, Shift+arrows 10 px. */
export const STEP = 1;
export const STEP_FAST = 10;

export type Handle =
    | 'top-left'
    | 'top'
    | 'top-right'
    | 'right'
    | 'bottom-right'
    | 'bottom'
    | 'bottom-left'
    | 'left';

/** In the order `spec/03` §4 lists them. */
export const HANDLES: readonly Handle[] = [
    'top-left',
    'top',
    'top-right',
    'right',
    'bottom-right',
    'bottom',
    'bottom-left',
    'left',
];

export type Hit =
    | { kind: 'handle'; handle: Handle }
    | { kind: 'inside' }
    | { kind: 'outside' };

export interface Modifiers {
    /** Shift: lock the aspect ratio. */
    aspectLock: boolean;
    /** Alt: treat the anchor as the centre rather than a corner. */
    fromCentre: boolean;
}

export const NO_MODIFIERS: Modifiers = { aspectLock: false, fromCentre: false };

export type Point = readonly [number, number];

const movesLeft = (h: Handle) => h === 'top-left' || h === 'left' || h === 'bottom-left';
const movesRight = (h: Handle) => h === 'top-right' || h === 'right' || h === 'bottom-right';
const movesTop = (h: Handle) => h === 'top-left' || h === 'top' || h === 'top-right';
const movesBottom = (h: Handle) =>
    h === 'bottom-left' || h === 'bottom' || h === 'bottom-right';

export function handleCentre(r: Rect, handle: Handle): Point {
    const left = r.x;
    const top = r.y;
    const right = r.x + r.width;
    const bottom = r.y + r.height;
    // Math.trunc, not a bare division: the Rust side is i32 and truncates.
    const midX = r.x + Math.trunc(r.width / 2);
    const midY = r.y + Math.trunc(r.height / 2);

    switch (handle) {
        case 'top-left':
            return [left, top];
        case 'top':
            return [midX, top];
        case 'top-right':
            return [right, top];
        case 'right':
            return [right, midY];
        case 'bottom-right':
            return [right, bottom];
        case 'bottom':
            return [midX, bottom];
        case 'bottom-left':
            return [left, bottom];
        case 'left':
            return [left, midY];
    }
}

/**
 * `spec/03` §5.1 fixes the precedence: handles first, then the interior, then a new
 * selection. Handles come first because their hit areas overhang the selection edge --
 * without that, a corner sitting on the screen edge cannot be grabbed.
 */
export function hitTest(r: Rect | null, point: Point, reach = HANDLE_HIT_RADIUS): Hit {
    if (r === null) return { kind: 'outside' };

    for (const handle of HANDLES) {
        const [hx, hy] = handleCentre(r, handle);
        if (
            Math.abs(point[0] - hx) <= reach &&
            Math.abs(point[1] - hy) <= reach
        )
            return { kind: 'handle', handle };
    }

    if (
        point[0] >= r.x &&
        point[0] <= r.x + r.width &&
        point[1] >= r.y &&
        point[1] <= r.y + r.height
    )
        return { kind: 'inside' };

    return { kind: 'outside' };
}

/**
 * Applies an aspect ratio by growing the smaller axis, so the selection always contains
 * the pointer's dominant extent and Shift feels like it is following the drag.
 */
function applyRatio(width: number, height: number, ratio: number): [number, number] {
    if (ratio <= 0) return [width, height];
    if (height === 0 || width / height >= ratio)
        return [width, sideBeside(width, width / ratio)];
    return [sideBeside(height, height * ratio), height];
}

/**
 * The side a ratio puts beside one of `side`. At least a pixel: a selection 100 times as wide
 * as high, pulled in to 49, came to a height of nothing, and was gone.
 */
function sideBeside(side: number, derived: number): number {
    return side > 0 ? Math.max(Math.round(derived), 1) : 0;
}

/**
 * The ratio a drag keeps, as width/height, or `null` for none (`spec/03` §5.1). The
 * toolbar's lock or ratio holds for as long as it is set, Shift or not. Otherwise it is
 * the ratio the selection had when Shift went down, kept until Shift comes up. `held` is
 * the ratio kept so far and `current` the selection as it is.
 *
 * The engine used to drop the ratio whenever Shift was up, the toolbar's with it, and to
 * apply one only while Shift was held: a plain drag after choosing 16:9 came out free
 * while the toolbar still said 16:9 (D136).
 */
export function dragRatio(
    shift: boolean,
    toolbarLocked: boolean,
    held: number | null,
    current: Rect | null,
): number | null {
    if (toolbarLocked) return held;
    if (!shift) return null;
    if (held !== null) return held;
    return current !== null && !isEmpty(current) ? current.width / current.height : null;
}

/**
 * Builds a selection from a drag. `lockedRatio` is width/height and is supplied by the
 * caller, because `spec/03` §5.1 says the ratio comes from the moment Shift was pressed
 * or from the toolbar -- the geometry does not choose it. See [`dragRatio`].
 */
export function rectFromDrag(
    anchor: Point,
    pointer: Point,
    modifiers: Modifiers = NO_MODIFIERS,
    lockedRatio: number | null = null,
): Rect {
    let dx = Math.abs(pointer[0] - anchor[0]);
    let dy = Math.abs(pointer[1] - anchor[1]);

    if (modifiers.aspectLock && lockedRatio !== null)
        [dx, dy] = applyRatio(dx, dy, lockedRatio);

    if (modifiers.fromCentre) {
        // Alt: the anchor is the centre, so the drag distance is a half-extent.
        return rect(anchor[0] - dx, anchor[1] - dy, dx * 2, dy * 2);
    }

    const x = pointer[0] < anchor[0] ? anchor[0] - dx : anchor[0];
    const y = pointer[1] < anchor[1] ? anchor[1] - dy : anchor[1];
    return rect(x, y, dx, dy);
}

/**
 * Resizes by dragging a handle. Corner handles keep the opposite corner fixed, edge
 * handles the opposite edge, on whichever side of it the pointer ends: dragging past it
 * turns the rect over rather than producing a negative size. From the centre it is the
 * opposite side that follows, and the one under the pointer stays there.
 */
export function resizeByHandle(
    r: Rect,
    handle: Handle,
    pointer: Point,
    modifiers: Modifiers = NO_MODIFIERS,
    lockedRatio: number | null = null,
): Rect {
    const across = movesLeft(handle) || movesRight(handle);
    const down = movesTop(handle) || movesBottom(handle);
    const sized = (width: number, height: number): [number, number] => {
        if (!modifiers.aspectLock || lockedRatio === null || lockedRatio <= 0) return [width, height];
        if (across && down) return applyRatio(width, height, lockedRatio);
        // An edge has moved one side only, which sets the other. Growing the smaller one, as a
        // corner does, left an edge that was pulled in where it was.
        return across
            ? [width, sideBeside(width, width / lockedRatio)]
            : [sideBeside(height, height * lockedRatio), height];
    };

    if (modifiers.fromCentre) {
        const [cx, cy] = centreOf(r);
        const [w, h] = sized(
            across ? Math.abs(pointer[0] - cx) * 2 : r.width,
            down ? Math.abs(pointer[1] - cy) * 2 : r.height,
        );
        return rect(cx - Math.trunc(w / 2), cy - Math.trunc(h / 2), w, h);
    }

    const [fx, fy] = fixedPoint(r, handle);
    const [w, h] = sized(
        across ? Math.abs(pointer[0] - fx) : r.width,
        down ? Math.abs(pointer[1] - fy) : r.height,
    );
    return rect(
        across && pointer[0] < fx ? fx - w : fx,
        down && pointer[1] < fy ? fy - h : fy,
        w,
        h,
    );
}

/**
 * Clamps a selection inside one monitor. `spec/01` §1: a selection spanning two
 * differently-scaled monitors is refused, so clamping is always to a single monitor.
 * Position moves before size shrinks, so dragging off the edge slides the selection. For
 * a move or a nudge; a drag that draws or resizes goes through [`clipToMonitor`].
 */
export function clampToMonitor(r: Rect, monitor: Rect): Rect {
    const width = Math.min(r.width, monitor.width);
    const height = Math.min(r.height, monitor.height);
    const x = clamp(r.x, monitor.x, monitor.x + monitor.width - width);
    const y = clamp(r.y, monitor.y, monitor.y + monitor.height - height);
    return rect(x, y, width, height);
}

/**
 * [`clampToMonitor`] for a selection that keeps a ratio, which is the largest of that ratio when
 * it does not fit. Each side was cut to the monitor on its own, and 1:1 chosen for a
 * selection 1600 wide on a screen 1080 high came out 1600x1080, with 1:1 lit (D229).
 */
export function fitToMonitor(r: Rect, monitor: Rect, lockedRatio: number | null = null): Rect {
    const fits = r.width <= monitor.width && r.height <= monitor.height;
    if (fits || lockedRatio === null || lockedRatio <= 0) return clampToMonitor(r, monitor);
    const [width, height] = withinRatio(
        Math.min(r.width, monitor.width), Math.min(r.height, monitor.height), lockedRatio);
    return clampToMonitor(rect(r.x, r.y, width, height), monitor);
}

/** The largest selection of a ratio in the middle of `r`, or `r` without one. */
export function middleOf(r: Rect, lockedRatio: number | null): Rect {
    if (lockedRatio === null || lockedRatio <= 0) return r;
    const [width, height] = withinRatio(r.width, r.height, lockedRatio);
    const [x, y] = [r.x + Math.trunc((r.width - width) / 2), r.y + Math.trunc((r.height - height) / 2)];
    return rect(x, y, width, height);
}

/** The largest of a ratio in `width` by `height`. */
function withinRatio(width: number, height: number, ratio: number): [number, number] {
    return width / height > ratio
        ? [sideBeside(height, height * ratio), height]
        : [width, sideBeside(width, width / ratio)];
}

/**
 * Keeps a selection that is being drawn or resized inside one monitor by cutting off what
 * lies outside it, never by moving it. [`clampToMonitor`]'s slide is right for a move but
 * not here: the edge opposite the pointer is the one the user is holding still, and a
 * slide moved it. `fixed` is the point held still: the press of a new drag, or
 * [`fixedPoint`] of a resize. With `lockedRatio` the cut rect is shrunk back to that
 * ratio, towards that point. `centred` says that the point is the selection's middle (Alt),
 * and then it stays the middle: both sides go as far as the nearer edge of the monitor lets
 * them. That is for a middle with room for two sides. One at the very edge of the monitor has
 * none that way, and is where the selection begins: it came to two pixels, however far it was
 * drawn. With most of a drag on the next monitor the selection is there, where it has no
 * middle to keep, and shrinks as it does without Alt. Without a ratio only the side that lies
 * outside is cut, and the one under the pointer stays there.
 */
export function clipToMonitor(
    r: Rect,
    monitor: Rect,
    fixed: Point,
    lockedRatio: number | null = null,
    centred = false,
): Rect {
    const cut = intersect(r, monitor);
    if (cut === null) return fitToMonitor(r, monitor, lockedRatio);
    if (lockedRatio === null || lockedRatio <= 0) return cut;

    const roomX = Math.min(fixed[0] - monitor.x, monitor.x + monitor.width - fixed[0]);
    const roomY = Math.min(fixed[1] - monitor.y, monitor.y + monitor.height - fixed[1]);
    const middleX = centred && roomX > AT_EDGE;
    const middleY = centred && roomY > AT_EDGE;
    const [width, height] = withinRatio(
        middleX ? Math.min(cut.width, 2 * roomX) : cut.width,
        middleY ? Math.min(cut.height, 2 * roomY) : cut.height,
        lockedRatio,
    );
    const keepLeft = fixed[0] <= cut.x + cut.width / 2;
    const keepTop = fixed[1] <= cut.y + cut.height / 2;
    return rect(
        middleX ? fixed[0] - Math.trunc(width / 2) : keepLeft ? cut.x : cut.x + cut.width - width,
        middleY ? fixed[1] - Math.trunc(height / 2) : keepTop ? cut.y : cut.y + cut.height - height,
        width,
        height,
    );
}

/** How near to an edge of its monitor the middle of a selection is at that edge. */
const AT_EDGE = 4;

/**
 * Where a drag is with the pointer at `pointer`: there, or `offset` from it, which is how far
 * beside the middle of a handle the press was. An edge of the screen that the pointer cannot
 * cross is as far as it goes, and with the pointer on the first or the last pixel it is there:
 * that pixel is where the pointer stops, and a drag from corner to corner was one short each
 * way, two of the picture's at 200 % (D229). Where another monitor begins the pointer goes on,
 * and the drag with it. One in the last half of the last pixel has been rounded to past it.
 */
export function reachedBy(pointer: Point, screens: readonly Screen[], offset: Point = [0, 0]): Point {
    const on = screenAt(pointer, screens)?.rect;
    if (on === undefined) return [pointer[0] + offset[0], pointer[1] + offset[1]];

    const [right, bottom] = [on.x + on.width, on.y + on.height];
    const [x, y] = [Math.min(pointer[0], right - 1), Math.min(pointer[1], bottom - 1)];
    const open = (beyondX: number, beyondY: number): boolean => screens.some(s => holds(s, beyondX, beyondY));
    const along = (at: number, by: number, from: number, to: number, before: boolean, after: boolean): number => {
        if (at === from && !before) return from;
        if (at === to - 1 && !after) return to;
        return clamp(at + by, before ? -Infinity : from, after ? Infinity : to);
    };
    return [
        along(x, offset[0], on.x, right, open(on.x - 1, y), open(right, y)),
        along(y, offset[1], on.y, bottom, open(x, on.y - 1), open(x, bottom)),
    ];
}

/** The screen a point of the pointer's is on, or the one it has been rounded to just past. */
function screenAt(point: Point, screens: readonly Screen[]): Screen | undefined {
    return screens.find(s => holds(s, ...point)) ?? screens.find(s => holds(s, ...point, 1));
}

function holds({ rect: m }: Screen, x: number, y: number, past = 0): boolean {
    return x >= m.x && x < m.x + m.width + past && y >= m.y && y < m.y + m.height + past;
}

/** What a drag draws from: where it was pressed, or the selection it found and the handle. */
export type Drag =
    | {
        readonly press: Point;
        /** From the pointer to the drag, once an edge has stopped the selection that Space carried. */
        readonly behind?: Point;
    }
    | {
        readonly from: Rect;
        readonly handle: Handle;
        /** Whether the hand has moved across, and up or down, since it took the handle. */
        readonly stirred?: readonly [boolean, boolean];
    };

function draw(drag: Drag, pointer: Point, modifiers: Modifiers, lockedRatio: number | null): Rect {
    return 'press' in drag
        ? rectFromDrag(drag.press, pointer, modifiers, lockedRatio)
        : resizeByHandle(drag.from, drag.handle, pointer, modifiers, lockedRatio);
}

/**
 * The selection a drag leaves with the pointer at `pointer`, cut to one monitor so that the
 * point the drag holds still does not move ([`clipToMonitor`]).
 *
 * That monitor is the one the pointer drew on, whatever a ratio adds: the side it adds can
 * reach over to the next one, and took the whole selection there while the pointer was
 * still on the first.
 *
 * It is worked out in whole pixels of the windows' on that monitor, which in the logical
 * layout are the stage's (`layout.ts`, D226). Put on them afterwards, one edge after the
 * other, a quarter of the squares came out a pixel off.
 *
 * `offset` is [`reachedBy`]'s. The monitor is chosen without the edge: pulled down along the
 * last pixels of one, a selection with a ratio was on the next. With Alt, one pressed on the
 * first pixel of a monitor has as much on the one before, and is on the one it was pressed on.
 *
 * A side that the hand has not moved yet stays where it is: with a handle taken on the last
 * pixel, a hand that only went along the edge had the side at the edge with its first pixel.
 */
export function drawnSelection(
    drag: Drag,
    pointer: Point,
    screens: readonly Screen[],
    modifiers: Modifiers = NO_MODIFIERS,
    lockedRatio: number | null = null,
    offset: Point = [0, 0],
): Rect {
    const ratio = modifiers.aspectLock ? lockedRatio : null;
    const behind = ('press' in drag ? drag.behind : undefined) ?? [0, 0];
    const stirred = ('from' in drag ? drag.stirred : undefined) ?? [true, true];
    const over: Point = [pointer[0] + offset[0] + behind[0], pointer[1] + offset[1] + behind[1]];
    const free = draw(drag, over, { ...modifiers, aspectLock: false }, null);
    const most = screens[monitorOf(free, screens.map(s => s.rect)) ?? -1];
    if (most === undefined) return free;
    const begun = 'press' in drag && modifiers.fromCentre ? screenAt(drag.press, screens) : undefined;
    const screen = begun !== undefined && overlapArea(free, begun.rect) === overlapArea(free, most.rect) ? begun : most;
    const edge = reachedBy(pointer, screens, offset);
    const reached: Point = [
        stirred[0] ? edge[0] + behind[0] : over[0],
        stirred[1] ? edge[1] + behind[1] : over[1],
    ];
    const own = ownPixels(screen);
    const there: Drag = 'press' in drag
        ? { press: own.point(drag.press) }
        : { from: own.rect(drag.from), handle: drag.handle };
    const held = 'press' in there
        ? there.press
        : modifiers.fromCentre ? centreOf(there.from) : fixedPoint(there.from, there.handle);
    const drawn = draw(there, own.point(reached), modifiers, ratio);
    return own.onStage(clipToMonitor(
        turnedInwards(drawn, own.monitor), own.monitor, held, ratio, modifiers.fromCentre));
}

/**
 * `r`, or if it begins where the monitor ends the same one on the near side of that edge. Pulled
 * straight along an edge, a drag says nothing of the side a ratio adds across it, which goes
 * right or down: off the screen here, and the corner that was held went with it (D229). At 300 %
 * the edge can be a part of a pixel past the monitor's last whole one.
 */
function turnedInwards(r: Rect, monitor: Rect): Rect {
    return rect(
        r.x >= monitor.x + monitor.width ? r.x - r.width : r.x,
        r.y >= monitor.y + monitor.height ? r.y - r.height : r.y,
        r.width,
        r.height,
    );
}

/**
 * A selection that was moved, or given another size by anything but a drag, back inside one
 * monitor: the one it is on, or the nearest. `change` is what to do to it there, in whole
 * pixels of the windows' (`layout.ts`, D226), of which the stage has `unit` to one.
 */
export function settledSelection(
    r: Rect,
    screens: readonly Screen[],
    lockedRatio: number | null = null,
    change: (own: Rect, unit: number) => Rect = own => own,
): Rect {
    const screen = screens[monitorOf(r, screens.map(s => s.rect)) ?? -1];
    if (screen === undefined) return change(r, 1);
    const own = ownPixels(screen);
    return own.onStage(fitToMonitor(change(own.moved(r), screen.unit), own.monitor, lockedRatio));
}

/** The way between the stage and whole pixels of the windows' on one monitor. */
function ownPixels({ rect: on, unit }: Screen) {
    const across = (x: number): number => on.x + Math.round((x - on.x) / unit);
    const down = (y: number): number => on.y + Math.round((y - on.y) / unit);
    const length = (side: number): number => Math.max(Math.round(side / unit), side > 0 ? 1 : 0);
    return {
        /** A last one that is not whole, as at 300 % on a screen 2000 high, is not one of them. */
        monitor: rect(on.x, on.y, Math.floor(on.width / unit), Math.floor(on.height / unit)),
        point: ([x, y]: Point): Point => [across(x), down(y)],
        /**
         * One that was moved: its place, and its size. With each edge put on the nearest pixel a
         * selection that came over from another monitor was a pixel larger and smaller by turns,
         * all the way.
         */
        moved: (r: Rect): Rect => rect(across(r.x), down(r.y), length(r.width), length(r.height)),
        /** Of nothing stays nothing, and of anything is at least a pixel. */
        rect: (r: Rect): Rect => rect(
            across(r.x),
            down(r.y),
            Math.max(across(r.x + r.width) - across(r.x), r.width > 0 ? 1 : 0),
            Math.max(down(r.y + r.height) - down(r.y), r.height > 0 ? 1 : 0),
        ),
        onStage: (r: Rect): Rect =>
            rect(on.x + (r.x - on.x) * unit, on.y + (r.y - on.y) * unit, r.width * unit, r.height * unit),
    };
}

/** Where a point lies in a selection, across and down: at its near edge, its middle or its far one. */
export function placeIn(r: Rect, point: Point): Point {
    const half = (at: number, from: number, length: number): number =>
        length <= 0 ? 0 : clamp(Math.round(((at - from) / length) * 2) / 2, 0, 1);
    return [half(point[0], r.x, r.width), half(point[1], r.y, r.height)];
}

/** The point that lies there in another one. The way back from [`placeIn`]. */
export function pointAt(r: Rect, place: Point): Point {
    return [r.x + Math.trunc(r.width * place[0]), r.y + Math.trunc(r.height * place[1])];
}

/** The middle of a selection, which Alt holds still. */
export function centreOf(r: Rect): Point {
    return [r.x + Math.trunc(r.width / 2), r.y + Math.trunc(r.height / 2)];
}

/**
 * The point a handle drag holds still on `r`, the selection as the drag found it: the
 * opposite corner, or for an edge handle the opposite edge's top or left end, which is
 * where [`resizeByHandle`] grows a locked ratio from.
 */
export function fixedPoint(r: Rect, handle: Handle): Point {
    return [movesLeft(handle) ? r.x + r.width : r.x, movesTop(handle) ? r.y + r.height : r.y];
}

/**
 * The selection a remembered rect restores to, or `null` when it is on no monitor any
 * more (the one it was drawn on has gone). A rect partly on screen is clamped to the
 * monitor holding most of it, as a drawn one would be.
 */
export function restoredRect(remembered: Rect | null | undefined, monitors: readonly Rect[]): Rect | null {
    if (remembered == null) return null;
    const index = dominantMonitor(remembered, monitors);
    return index === null ? null : clampToMonitor(remembered, monitors[index]!);
}

/**
 * What All-In-One opens with selected. In Fullscreen that is the whole of `monitor`, the
 * pointer's, as it is when Fullscreen is chosen from the toolbar: the remembered area was
 * restored there too, so the overlay opened with Fullscreen lit round an area's cutout, and
 * Enter captured the cutout (D207). `replaced` is what another mode gets back: the
 * remembered area, or the middle half when there is none, because a whole monitor left
 * selected in Area could be neither moved nor drawn over.
 */
export function openingSelection(
    fullscreen: boolean,
    restored: Rect | null,
    monitor: Rect,
): { selected: Rect | null; replaced: Rect | null } {
    if (!fullscreen) return { selected: restored, replaced: null };
    return { selected: { ...monitor }, replaced: restored ?? middleHalf(monitor) };
}

/**
 * Applies a value typed into the toolbar's W or H field, in **physical** pixels, to a
 * logical selection anchored at its top-left. Under a lock only one field can be
 * honoured, the other following it, so a caller passes the field that was edited and
 * `null` for the other; width wins when both come.
 */
export function typedSize(
    r: Rect,
    physicalWidth: number | null,
    physicalHeight: number | null,
    scale: number,
    lockedRatio: number | null = null,
): Rect {
    const logical = (value: number): number => Math.max(1, Math.round(value / scale));
    let next = r;
    if (physicalWidth !== null) next = setWidth(next, logical(physicalWidth), lockedRatio);
    if (physicalHeight !== null && (physicalWidth === null || lockedRatio === null))
        next = setHeight(next, logical(physicalHeight), lockedRatio);
    return next;
}

function clamp(value: number, low: number, high: number): number {
    return Math.min(Math.max(value, low), high);
}

function overlapArea(a: Rect, b: Rect): number {
    const x = Math.min(a.x + a.width, b.x + b.width) - Math.max(a.x, b.x);
    const y = Math.min(a.y + a.height, b.y + b.height) - Math.max(a.y, b.y);
    return x <= 0 || y <= 0 ? 0 : x * y;
}

/**
 * The part of `a` that lies inside `b`, or `null` when they do not overlap.
 *
 * The overlay's dim needs this per monitor: each root arranges its four dim pieces around
 * **its own** share of the selection, so a root the selection never touches dims all of
 * itself instead of tiling around a rect that is somewhere else entirely.
 */
export function intersect(a: Rect, b: Rect): Rect | null {
    const x = Math.max(a.x, b.x);
    const y = Math.max(a.y, b.y);
    const right = Math.min(a.x + a.width, b.x + b.width);
    const bottom = Math.min(a.y + a.height, b.y + b.height);
    if (right <= x || bottom <= y) return null;
    return rect(x, y, right - x, bottom - y);
}

/**
 * The four dim rectangles for one monitor, in **monitor-local** coordinates.
 *
 * `spec/03` §4 asks for "uniform translucent black outside the selection", and the user's
 * words for the requirement are better than the spec's: *everything that's not the
 * selection is greyed out.* Four rects -- above, below, left, right -- because a
 * rectangle with a rectangular hole is exactly four rectangles, and because moving four
 * existing actors costs nothing on the drag path.
 *
 * Pure and tested here rather than inline in `root.ts` because the invariant is worth
 * asserting and the failure is invisible in a screenshot: `screenshotUIGroup` is excluded
 * from captures (`docs/decisions.md` D22), so the only way this gets checked without a
 * person looking at two physical monitors is arithmetic. The bug that prompted the
 * extraction had one monitor computing a **2700 px wide** dim piece for a 2560 px screen.
 *
 * Guarantees, all asserted in `selection.test.ts`:
 *
 * - every piece lies inside the monitor;
 * - the pieces do not overlap each other;
 * - together they cover the monitor exactly, minus the selection's own share of it;
 * - a monitor the selection does not touch is covered by one full-monitor piece.
 */
export function dimPieces(monitor: Rect, selection: Rect | null): [Rect, Rect, Rect, Rect] {
    const whole: [Rect, Rect, Rect, Rect] = [
        rect(0, 0, monitor.width, monitor.height),
        rect(0, 0, 0, 0),
        rect(0, 0, 0, 0),
        rect(0, 0, 0, 0),
    ];
    if (selection === null) return whole;
    const part = intersect(selection, monitor);
    if (part === null) return whole;

    const left = part.x - monitor.x;
    const top = part.y - monitor.y;
    const right = left + part.width;
    const bottom = top + part.height;

    return [
        rect(0, 0, monitor.width, top),
        rect(0, bottom, monitor.width, monitor.height - bottom),
        rect(0, top, left, part.height),
        rect(right, top, monitor.width - right, part.height),
    ];
}

/** The monitor holding the largest share of the selection, the first of equals, or null if none does. */
export function dominantMonitor(r: Rect, monitors: readonly Rect[]): number | null {
    let best: number | null = null;
    let bestArea = 0;
    monitors.forEach((monitor, index) => {
        const area = overlapArea(r, monitor);
        if (area > bestArea) {
            bestArea = area;
            best = index;
        }
    });
    return best;
}

/**
 * The monitor a selection is on: [`dominantMonitor`], and when none holds any of it the one it
 * has the least way to get inside of ([`clampToMonitor`]). One pushed past the left edge was on
 * no monitor, so nothing brought it back, and it was gone from the screen. Measured from edge to
 * edge, one pushed off beside two monitors was as far from both, and went over to the first of
 * them. One of nothing, which a pull straight down is, counts as a pixel wide. Null only
 * without monitors.
 */
export function monitorOf(r: Rect, monitors: readonly Rect[]): number | null {
    const solid = rect(r.x, r.y, Math.max(r.width, 1), Math.max(r.height, 1));
    const holding = dominantMonitor(solid, monitors);
    if (holding !== null) return holding;
    let nearest: number | null = null;
    let least = Infinity;
    monitors.forEach((m, index) => {
        const inside = clampToMonitor(solid, m);
        const away = Math.hypot(inside.x - solid.x, inside.y - solid.y);
        if (away < least) {
            least = away;
            nearest = index;
        }
    });
    return nearest;
}

/** A monitor's logical rect plus its scale, for [`resolveRectScale`]. */
export interface ScaledMonitor {
    rect: Rect;
    scale: number;
}

/** What a caller-supplied rect resolves to, or why it cannot be captured. */
export type RectResolution =
    | { ok: true; scale: number; monitor: number }
    | { ok: false; reason: string };

/**
 * Decides the scale for a rect that did **not** come from the overlay, and refuses the
 * cases `spec/01` §1 says must be refused.
 *
 * The overlay clamps a drag to one monitor as it happens, so a selection can never span
 * two. An explicit rect -- from the CLI, a `octosnap://` link, or `previous-area` after
 * the displays have been rearranged -- bypasses that entirely, and at mixed scale the
 * result is a capture whose size nothing can predict. Measured on a real two-monitor rig
 * (eDP-1 1536x960 @1.25 at (443,1440), DP-6 2560x1440 @1 at (0,0)): a logical 600x400
 * rect straddling the boundary produced a **750x500** PNG while the twin claimed scale 1,
 * because `Shell.Screenshot.screenshot_area` picks its own scale across the span. That
 * breaks `spec/10` §3.3's promise that `rect` x `scale` is the file's size, and with it
 * `ACT-07`'s `{w}`/`{h}` tokens.
 *
 * A rect spanning two monitors of the **same** scale is fine and is allowed: there is no
 * ambiguity, and a shot across two matched displays is a reasonable thing to ask for.
 *
 * Mirrors nothing in Rust yet -- the app never resolves a rect itself -- but the rule is
 * `spec/01` §1's and `crates/core/src/selection.rs`'s `dominant_monitor` is its sibling.
 */
export function resolveRectScale(
    r: Rect,
    monitors: readonly ScaledMonitor[],
): RectResolution {
    const touched: number[] = [];
    monitors.forEach((monitor, index) => {
        if (overlapArea(r, monitor.rect) > 0) touched.push(index);
    });

    if (touched.length === 0)
        return { ok: false, reason: 'the rect is not on any monitor' };

    const scales = new Set(touched.map(i => monitors[i]!.scale));
    if (scales.size > 1) {
        const list = touched.map(i => scaleLabel(monitors[i]!.scale)).join(' and ');
        return {
            ok: false,
            reason:
                `the rect spans monitors at different scales (${list}); ` +
                'capture it on one display at a time',
        };
    }

    // The dominant monitor among equals, so the twin names the one holding most of it.
    const dominant = dominantMonitor(r, monitors.map(m => m.rect)) ?? touched[0]!;
    return { ok: true, scale: monitors[dominant]!.scale, monitor: dominant };
}

/** The scales of the monitors a rect lies on, largest first; none for a rect on none. */
export function scalesUnder(r: Rect, monitors: readonly ScaledMonitor[]): number[] {
    const on = monitors.filter(m => overlapArea(r, m.rect) > 0).map(m => m.scale);
    return [...new Set(on)].sort((a, b) => b - a);
}

/**
 * The scales a window's pixels could be at (D138): 1, each monitor's under it, and the
 * whole number above each.
 *
 * A window is captured from its own buffer, and its client chose the scale of that: the
 * monitor's for a client drawing at fractional scales, and the next whole number for one
 * that does not. The nested shell's software-drawn GTK gets a 2x buffer on a 125 % monitor
 * and a 3x one on a 250 % monitor, and an X11 client through Xwayland was 1x on a 100 %
 * monitor and 2x on a 125 % one. Across two monitors it is the larger scale. Taking the
 * monitor's scale made a twin 813x558 for a 508x349 window on a 125 % monitor, and twice a
 * window's size across a 100 % and a 200 % one.
 */
function windowScales(scales: readonly number[]): number[] {
    return [...new Set([1, ...scales, ...scales.map(s => Math.ceil(s))])];
}

/**
 * The scale at which a window capture's PNG is exactly the window's buffer, or `null` when
 * it is at none (D138).
 *
 * A Wayland client's image is its buffer and nothing else, so its size is the buffer rect's
 * at the client's scale, to a pixel of rounding. That is exact where [`imageScale`] has to
 * judge a margin, and it keeps the buffer's own origin for the twin.
 */
export function bufferScale(
    buffer: { width: number; height: number },
    png: { width: number; height: number },
    scales: readonly number[],
): number | null {
    let found: number | null = null;
    for (const scale of windowScales(scales)) {
        const width = Math.round(Math.fround(buffer.width * scale));
        const height = Math.round(Math.fround(buffer.height * scale));
        if (Math.abs(png.width - width) > 1 || Math.abs(png.height - height) > 1) continue;
        if (found === null || scale > found) found = scale;
    }
    return found;
}

/**
 * The scale a window capture's pixels are at, told from the file and the window's frame
 * (D138), or `null` when the file fits none. For an image that is more than the buffer,
 * which [`bufferScale`] cannot place.
 *
 * The PNG is the window with a margin round its frame: the shadow, the compositor's or the
 * client's own. A shadow is about as wide on every side, so of the scales the window could be
 * at, it is one at which the file is the frame with an even margin, and of those the
 * largest: at a smaller one, the margin would have to be the window drawn larger. Even to a
 * logical pixel and a physical one: a client's shadow falls a little lower than it spreads,
 * and GTK 4's is 14 at each side, 12 above and 17 below. With a physical pixel alone that
 * missed the 3x buffer on a 250 % monitor. No Rust twin: the app is handed the scale in the
 * twin and never sees a window's buffer.
 */
export function imageScale(
    frame: { width: number; height: number },
    png: { width: number; height: number },
    scales: readonly number[],
): number | null {
    let found: number | null = null;
    for (const scale of windowScales(scales)) {
        const marginX = (png.width / scale - frame.width) / 2;
        const marginY = (png.height / scale - frame.height) / 2;
        // A physical pixel of rounding, in logical ones.
        const slack = 1 / scale;
        if (marginX < -slack || marginY < -slack || Math.abs(marginX - marginY) > 1 + slack) continue;
        if (found === null || scale > found) found = scale;
    }
    return found;
}

export type Direction = 'left' | 'right' | 'up' | 'down';

export function nudge(r: Rect, direction: Direction, step: number): Rect {
    const dx = direction === 'left' ? -step : direction === 'right' ? step : 0;
    const dy = direction === 'up' ? -step : direction === 'down' ? step : 0;
    return rect(r.x + dx, r.y + dy, r.width, r.height);
}

/**
 * Resizes from the bottom-right. A selection never shrinks below 1x1: `spec/03` §5.1
 * says 1x1 is legal, and zero is not a selection at all. With `lockedRatio` the other side
 * follows, as it does for a typed size.
 */
export function resizeByKey(
    r: Rect,
    direction: Direction,
    step: number,
    lockedRatio: number | null = null,
): Rect {
    const by = direction === 'left' || direction === 'up' ? -step : step;
    return direction === 'left' || direction === 'right'
        ? setWidth(r, r.width + by, lockedRatio)
        : setHeight(r, r.height + by, lockedRatio);
}

/** Sets an exact width, anchored at the top-left. The lock drives the other field. */
export function setWidth(r: Rect, width: number, lockedRatio: number | null = null): Rect {
    const w = Math.max(width, 1);
    const h =
        lockedRatio !== null && lockedRatio > 0
            ? Math.max(Math.round(w / lockedRatio), 1)
            : r.height;
    return rect(r.x, r.y, w, h);
}

/** Sets an exact height, anchored at the top-left. */
export function setHeight(r: Rect, height: number, lockedRatio: number | null = null): Rect {
    const h = Math.max(height, 1);
    const w =
        lockedRatio !== null && lockedRatio > 0
            ? Math.max(Math.round(h * lockedRatio), 1)
            : r.width;
    return rect(r.x, r.y, w, h);
}

/** True when a press-release pair was a click rather than a drag. */
export function isClick(anchor: Point, release: Point, interfaceScale = 1): boolean {
    return (
        Math.abs(release[0] - anchor[0]) < CLICK_THRESHOLD * interfaceScale &&
        Math.abs(release[1] - anchor[1]) < CLICK_THRESHOLD * interfaceScale
    );
}

/**
 * The item `step` places after `current`, wrapping at both ends: Tab and Shift+Tab through
 * the All-In-One toolbar's modes and through the window picker's windows (D137). From
 * nothing, or from something no longer in the list, a step forward lands on the first
 * item and a step back on the last.
 */
export function cycle<T>(items: readonly T[], current: T | null, step: number): T | null {
    const count = items.length;
    if (count === 0) return null;
    const at = current === null ? -1 : items.indexOf(current);
    if (at < 0) return (step >= 0 ? items[0] : items[count - 1]) ?? null;
    return items[(((at + step) % count) + count) % count] ?? null;
}

/**
 * The middle half of a monitor, which the keyboard starts from when there is no
 * selection. Arrows and Tab act on a selection, and with none the only way to make one
 * was the pointer (D137).
 */
export function middleHalf(monitor: Rect): Rect {
    const width = Math.max(Math.round(monitor.width / 2), 1);
    const height = Math.max(Math.round(monitor.height / 2), 1);
    return rect(
        monitor.x + Math.round((monitor.width - width) / 2),
        monitor.y + Math.round((monitor.height - height) / 2),
        width,
        height,
    );
}

/**
 * A monitor scale as a person reads it: `133%`, not `1.3333333730697632x`.
 *
 * The reason this exists is that the refusal message in `resolveRectScale` is shown to the
 * user, and the raw number is what Mutter reports -- a `float32` approximation of 4/3,
 * printed in full. "spans monitors at different scales (1.3333333730697632x and 1x)" is
 * technically complete and unreadable. GNOME's own Displays panel says 133 %, so the
 * message now speaks the same language as the setting the user would go and change.
 */
export function scaleLabel(scale: number): string {
    return `${Math.round(scale * 100)}%`;
}

/**
 * Converts a logical rect to physical pixels, **rounding to nearest as Mutter does**
 * (`spec/01` §1). Mirrors `Rect::to_physical`; `docs/decisions.md` D23 is why it is
 * nearest rather than outward.
 */
export function toPhysical(r: Rect, scale: number): [number, number] {
    return [
        Math.max(Math.round(r.width * scale), 0),
        Math.max(Math.round(r.height * scale), 0),
    ];
}

/**
 * Slides `box` until it lies inside the monitor holding `anchor`, without resizing it. A
 * box larger than the monitor keeps its top-left corner on screen. An anchor on no
 * monitor leaves the box where it is.
 */
export function keepOnMonitor(box: Rect, anchor: Point, monitors: readonly Rect[]): Rect {
    const [ax, ay] = anchor;
    const monitor = monitors.find(
        m => ax >= m.x && ax < m.x + m.width && ay >= m.y && ay < m.y + m.height,
    );
    if (monitor === undefined) return box;
    const x = Math.max(Math.min(box.x, monitor.x + monitor.width - box.width), monitor.x);
    const y = Math.max(Math.min(box.y, monitor.y + monitor.height - box.height), monitor.y);
    return rect(x, y, box.width, box.height);
}
