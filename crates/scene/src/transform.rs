// SPDX-License-Identifier: GPL-3.0-or-later

//! `spec/05` §4.12's Resize, Rotate and Flip, as arithmetic on the whole document.
//!
//! > Resize dialog: width/height in px with lock, or percent; resampling Lanczos3;
//! > applies to the base image and scales object coordinates. Rotate 90° left/right, flip
//! > horizontal: transform base and objects.
//!
//! **Nothing here resamples anything**, and that is the decision (`docs/decisions.md`
//! D91). The base image is a file plus the rectangle it occupies, and the renderer already
//! draws it into that rectangle; so a resize is a new rectangle and a rotate is a new way
//! of laying the same pixels into one. What that buys is the same thing D52 bought for the
//! crop: the operation is one undoable command, a resize to 40 % and back is the original
//! image rather than the original image resampled twice, and `spec/05` §6's "preview ==
//! export by construction" needs no second code path for a document that has been rotated.
//!
//! So the base carries an [`Orientation`] -- one of the eight ways a rectangle can be laid
//! down -- and so does each picture that was inserted ([`Geometry::Image`], D222). Everything
//! else in the document is *moved*: every object's coordinates, the canvas, and the rect a
//! §4.13 background laid out. Moving them is what keeps the rest of the editor from having to
//! know this happened. A tool drawing an arrow after a rotate is drawing in the same document
//! space it always was.

use serde::{Deserialize, Serialize};

use crate::background::BackgroundParams;
use crate::command::Command;
use crate::geometry::{Bounds, Point};
use crate::object::{Geometry, Object};
use crate::scene::{Base, Scene};

/// How the base image's pixels lie in the document: `quarter` clockwise turns, then a
/// horizontal mirror.
///
/// The eight elements of the square's symmetry group, in the order the renderer applies
/// them -- mirror first in the texture's own space, then the turns -- which is why
/// composing a *new* operation onto an existing orientation is not simply addition. A
/// mirror applied to a document that is already turned reflects the turn as well, and
/// [`Orientation::mirror`] is that one line of algebra.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Orientation {
    /// 0, 1, 2 or 3 quarter turns clockwise.
    #[serde(default)]
    pub quarter: u8,
    #[serde(default)]
    pub mirrored: bool,
}

impl Orientation {
    pub const UPRIGHT: Self = Self { quarter: 0, mirrored: false };

    /// Whether the base is stored the way it is shown, which is the case worth not writing
    /// to a project file.
    #[must_use]
    pub const fn is_upright(&self) -> bool {
        self.quarter == 0 && !self.mirrored
    }

    /// Whether the turns swap the base image's width and height.
    #[must_use]
    pub const fn swaps_axes(&self) -> bool {
        self.quarter % 2 == 1
    }

    /// This orientation with `turns` more clockwise quarter turns in front of it.
    #[must_use]
    pub const fn turned(self, turns: u8) -> Self {
        Self { quarter: (self.quarter + turns) % 4, mirrored: self.mirrored }
    }

    /// Where a point of the **stored image** lands in the document, given the document's
    /// size in units.
    ///
    /// `spec/05` §4.7's smart highlighter is why this exists: the detector reads the base
    /// image's own pixels, and on a document that has been turned those are not the
    /// document's own axes. Reading the wrong rows would snap a stroke to a line that is
    /// not there, silently -- which is worse than not snapping at all.
    #[must_use]
    pub fn place(self, point: Point, width: f64, height: f64) -> Point {
        // The stored image's rect: the document's, with the axes put back.
        let (tw, _th) = if self.swaps_axes() { (height, width) } else { (width, height) };
        let x = if self.mirrored { tw - point.x } else { point.x };
        let y = point.y;
        match self.quarter {
            1 => Point::new(width - y, x),
            2 => Point::new(width - x, height - y),
            3 => Point::new(y, height - x),
            _ => Point::new(x, y),
        }
    }

    /// The inverse of [`Self::place`]: where a document point is in the stored image.
    #[must_use]
    pub fn unplace(self, point: Point, width: f64, height: f64) -> Point {
        let (tw, _th) = if self.swaps_axes() { (height, width) } else { (width, height) };
        let turned = match self.quarter {
            1 => Point::new(point.y, width - point.x),
            2 => Point::new(width - point.x, height - point.y),
            3 => Point::new(height - point.y, point.x),
            _ => point,
        };
        Point::new(if self.mirrored { tw - turned.x } else { turned.x }, turned.y)
    }

    /// This orientation with a horizontal mirror in front of it.
    ///
    /// `M · R^q · M^m = R^-q · M^(m+1)`: reflecting a turned document turns it the other
    /// way. Getting this wrong is invisible until the user rotates *and then* flips, which
    /// is exactly the sequence nobody tries until the feature ships.
    #[must_use]
    pub const fn mirror(self) -> Self {
        Self { quarter: (4 - self.quarter) % 4, mirrored: !self.mirrored }
    }
}

/// One of `spec/05` §4.12's operations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Transform {
    /// The base image's new size in document units. §4.12's dialog offers it as a width, a
    /// height or a percentage; all three arrive here as the size they mean.
    ///
    /// The **base** and not the canvas, because §4.12 says "applies to the base image" --
    /// and because with §4.13's padding on, the canvas is a number the background tool
    /// derives rather than one the user can set directly.
    Resize {
        width: f64,
        height: f64,
    },
    RotateLeft,
    RotateRight,
    FlipHorizontal,
    /// Not in §4.12, which lists "flip horizontal" only. [P], and one line: a menu with
    /// three of the four is a menu with a hole in it.
    FlipVertical,
}

impl Transform {
    /// §4.12's dialog as a percentage: the same size, scaled.
    #[must_use]
    pub fn percent(base: &Base, percent: f64) -> Self {
        Self::Resize { width: base.width * percent / 100.0, height: base.height * percent / 100.0 }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Resize { .. } => "Resize",
            Self::RotateLeft => "Rotate left",
            Self::RotateRight => "Rotate right",
            Self::FlipHorizontal => "Flip horizontal",
            Self::FlipVertical => "Flip vertical",
        }
    }
}

/// What a [`Transform`] does to a point, and to everything made of points.
///
/// Built once per operation and then applied to the base, the canvas and every object, so
/// none of them can drift from the others: the failure this shape prevents is a rotate
/// that moves the picture and forgets the arrow on it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mapping {
    sx: f64,
    sy: f64,
    /// Clockwise quarter turns, applied after the scale.
    quarter: u8,
    mirrored: bool,
    /// The translation that puts the mapped base image back at the document's origin,
    /// which is the one place [`Base`] can be: it has a size and no position.
    tx: f64,
    ty: f64,
}

impl Mapping {
    /// The mapping a transform implies for this scene, or `None` if it would collapse the
    /// document to nothing.
    #[must_use]
    pub fn of(scene: &Scene, transform: Transform) -> Option<Self> {
        let (bw, bh) = (scene.base.width, scene.base.height);
        if !(bw > 0.0 && bh > 0.0) {
            return None;
        }
        let mut mapping = match transform {
            Transform::Resize { width, height } => {
                if !(width > 0.0 && height > 0.0 && width.is_finite() && height.is_finite()) {
                    return None;
                }
                Self { sx: width / bw, sy: height / bh, ..Self::identity() }
            }
            Transform::RotateRight => Self { quarter: 1, ..Self::identity() },
            Transform::RotateLeft => Self { quarter: 3, ..Self::identity() },
            Transform::FlipHorizontal => Self { mirrored: true, ..Self::identity() },
            // A vertical flip is a half turn and a horizontal one, which is why there is
            // no third bit to store: `R² · M` **is** the vertical mirror.
            Transform::FlipVertical => Self { quarter: 2, mirrored: true, ..Self::identity() },
        };
        // The base image always sits at the origin, so whatever the linear part did to its
        // rect has to be translated back.
        let a = mapping.linear(Point::new(0.0, 0.0));
        let b = mapping.linear(Point::new(bw, bh));
        mapping.tx = -a.x.min(b.x);
        mapping.ty = -a.y.min(b.y);
        Some(mapping)
    }

    const fn identity() -> Self {
        Self { sx: 1.0, sy: 1.0, quarter: 0, mirrored: false, tx: 0.0, ty: 0.0 }
    }

    fn linear(self, point: Point) -> Point {
        let (x, y) = (point.x * self.sx, point.y * self.sy);
        let (x, y) = match self.quarter {
            1 => (-y, x),
            2 => (-x, -y),
            3 => (y, -x),
            _ => (x, y),
        };
        Point::new(if self.mirrored { -x } else { x }, y)
    }

    /// Where a document point ends up.
    #[must_use]
    pub fn point(self, point: Point) -> Point {
        let moved = self.linear(point);
        Point::new(moved.x + self.tx, moved.y + self.ty)
    }

    /// Where a rectangle ends up. Axis-aligned throughout, so its two opposite corners are
    /// the whole answer.
    #[must_use]
    pub fn bounds(self, bounds: Bounds) -> Bounds {
        let r = bounds.normalised();
        Bounds::from_corners(
            self.point(Point::new(r.x, r.y)),
            self.point(Point::new(r.x + r.width, r.y + r.height)),
        )
    }

    /// What a length becomes: the area-preserving mean of the two axes.
    ///
    /// One number for two factors, because the things it is applied to -- a corner radius,
    /// a counter's badge, a font size, the width a snapped highlighter stroke covers -- are
    /// round or square and cannot be anything else. A non-uniform resize is the only case
    /// where the choice shows, and the geometric mean is the one that keeps a badge the
    /// same *area* fraction of the picture it was on.
    #[must_use]
    pub fn length(self) -> f64 {
        (self.sx * self.sy).abs().sqrt()
    }

    /// The base after the transform: the same file, a new rect, a new orientation.
    #[must_use]
    pub fn base(self, base: &Base) -> Base {
        let (width, height) = (base.width * self.sx, base.height * self.sy);
        let (width, height) = if self.quarter % 2 == 1 { (height, width) } else { (width, height) };
        let orientation = self.orientation(base.orientation);
        Base {
            file: base.file.clone(),
            width,
            height,
            // Pixels per document unit, and the pixels did not change: a document scaled
            // to half its size has twice the detail per unit, which is what a redaction's
            // rasteriser reads to decide how finely to render.
            scale: base.scale / self.length().max(f64::EPSILON),
            orientation,
        }
    }

    /// How a picture that lay as `was` lies afterwards: the capture, and each inserted one.
    /// The turns go on first and then the mirror, the order [`Self::linear`] moves points in.
    #[must_use]
    const fn orientation(self, was: Orientation) -> Orientation {
        let turned = was.turned(self.quarter);
        if self.mirrored { turned.mirror() } else { turned }
    }

    /// Moves one object. Answers whether anything about it changed.
    pub fn apply(self, object: &mut Object) -> bool {
        self.apply_measured(object, None)
    }

    /// [`Self::apply`], with the caller's measurement of a label's box as drawn, plate
    /// included: a label is placed by its top-left corner, which a turn or a flip moves to
    /// the far side of the box, so the box has to be the one the user sees. Without one the
    /// estimate [`Object::bounds`] makes is used.
    pub fn apply_measured(self, object: &mut Object, measured: Option<Bounds>) -> bool {
        let before = object.clone();
        let estimate = object.bounds();
        let move_point = |p: &mut Point| *p = self.point(*p);
        let move_bounds = |b: &mut Bounds| *b = self.bounds(*b);
        let length = self.length();
        match &mut object.geometry {
            Geometry::Arrow { start, end, ctrl, .. } => {
                move_point(start);
                move_point(end);
                if let Some(c) = ctrl {
                    move_point(c);
                }
            }
            Geometry::Line { start, end } => {
                move_point(start);
                move_point(end);
            }
            Geometry::Rect { bounds, radius, .. } => {
                move_bounds(bounds);
                *radius *= length;
            }
            Geometry::Ellipse { bounds }
            | Geometry::Spotlight { bounds, .. }
            | Geometry::Redact { bounds, .. }
            | Geometry::Crop { canvas_rect: bounds } => move_bounds(bounds),
            // An inserted picture is turned and mirrored with the document, as the capture
            // is: moved by its bounds alone, a quarter turn squashed it into them.
            Geometry::Image { bounds, orientation, .. } => {
                move_bounds(bounds);
                *orientation = self.orientation(*orientation);
            }
            // The position moves and the *box* follows it: a text run's origin is its
            // top-left corner, which is a different corner after a turn.
            Geometry::Text { pos, font_size, width, tail, .. } => {
                if let Some(tip) = tail {
                    move_point(tip);
                }
                let box_before = measured.unwrap_or(estimate).normalised();
                // A plate stands the box off the glyphs by the same amount on every side,
                // and that margin grows with the font.
                let (dx, dy) = (pos.x - box_before.x, pos.y - box_before.y);
                let moved = self.bounds(box_before);
                *pos = Point::new(moved.x + dx * length, moved.y + dy * length);
                *font_size *= length;
                if let Some(width) = width {
                    *width = (*width * length).max(f64::EPSILON);
                }
            }
            Geometry::Path { points, band, .. } => {
                points.iter_mut().for_each(move_point);
                if let Some(band) = band {
                    *band *= length;
                }
            }
            Geometry::Counter { center, radius, tail, .. } => {
                move_point(center);
                if let Some(tip) = tail {
                    move_point(tip);
                }
                *radius *= length;
            }
            Geometry::Magnifier { center, radius, source, .. } => {
                move_point(center);
                move_point(source);
                *radius *= length;
            }
            // §4.13's background is the canvas, so it has no rect of its own -- but it
            // remembers the one it laid out (D89), and that one is in the base image's
            // coordinates and moves with everything else.
            Geometry::Background { params, source, .. } => {
                if let Some(source) = source {
                    move_bounds(source);
                }
                *params = self.params(params);
            }
        }
        *object != before
    }

    /// §4.13's parameters after the transform.
    ///
    /// The lengths scale, the ratio turns over with the page, and the 3 × 3 alignment
    /// follows the corner it was pointing at -- a picture in the top-left of a landscape
    /// canvas is in the top-right after a clockwise turn, and a user who rotates a
    /// composed background expects the composition to rotate with it.
    #[must_use]
    pub fn params(self, params: &BackgroundParams) -> BackgroundParams {
        let length = self.length();
        BackgroundParams {
            background: params.background.clone(),
            padding: params.padding * length,
            inset: params.inset * length,
            corner_radius: params.corner_radius,
            ratio: params.ratio.map(|r| {
                if self.quarter % 2 == 1 {
                    crate::background::Ratio::new(r.height, r.width)
                } else {
                    r
                }
            }),
            alignment: self.alignment(params.alignment),
            auto_balance: params.auto_balance,
            shadow_intensity: params.shadow_intensity,
        }
    }

    /// Where a 3 × 3 alignment index lands.
    fn alignment(self, index: u8) -> u8 {
        let index = index.min(8);
        let (mut row, mut col) = (index / 3, index % 3);
        for _ in 0..self.quarter {
            let was = (row, col);
            row = was.1;
            col = 2 - was.0;
        }
        if self.mirrored {
            col = 2 - col;
        }
        row * 3 + col
    }

    /// The canvas after the transform.
    ///
    /// Two answers, because the canvas has two owners. With a §4.13 background on, the
    /// canvas is *derived* -- it is whatever `background::layout` says the padded,
    /// inset, ratio-grown picture needs -- so it is recomputed from the moved parameters.
    /// Without one, or with the plain fill a crop beyond the image leaves behind (D52),
    /// the canvas is a rect the user dragged and it simply moves, in the picture's
    /// coordinates, which are the canvas's then. A plain colour the panel laid out is a
    /// background like any other: over a crop its canvas is at the origin, and moved as if it
    /// were the picture's it left the picture (D191).
    ///
    /// A crop made after the background narrows the export, not the layout, so the canvas
    /// is then no longer the one the layout derives. It is taken back into the picture's
    /// coordinates through the placement it had, moved with the picture, and put out again
    /// through the placement the moved background gives, so the crop survives the turn.
    #[must_use]
    pub fn canvas(self, scene: &Scene) -> Bounds {
        if let Some((source, params)) = scene.frame() {
            let moved = self.params(params);
            if crate::background::layout(source, params).canvas == scene.canvas {
                return crate::background::layout(self.bounds(source), &moved).canvas;
            }
            let inside = self.bounds(scene.canvas_in_picture());
            return self.placement(scene).apply_bounds(inside);
        }
        self.bounds(scene.canvas)
    }

    /// Where the picture sits in the canvas once the transform has moved the background
    /// that places it: [`Scene::placement`], read from the moved source and parameters.
    fn placement(self, scene: &Scene) -> crate::scene::Placement {
        let Some((source, params)) = scene.background_source() else {
            return crate::scene::Placement::NONE;
        };
        let source = self.bounds(source);
        let out = crate::background::layout(source, &self.params(params));
        crate::scene::Placement {
            x: out.image.x - source.x * out.scale,
            y: out.image.y - source.y * out.scale,
            scale: out.scale,
        }
    }
}

/// `spec/05` §4.12 as one undoable step (`spec/05` §5.2).
///
/// A [`Command::Batch`] of the base, every object that moved, and the canvas -- so one
/// Ctrl+Z puts a rotated document back, and `spec/05` §11 item 4's byte-identical
/// `objects.json` holds because every member carries its own `before`.
///
/// `None` when the transform would change nothing, which is what a resize to the size the
/// document already is asks for.
#[must_use]
pub fn plan(scene: &Scene, transform: Transform) -> Option<Command> {
    plan_measured(scene, transform, &|_| None)
}

/// [`plan`], with the caller's measurement of the objects it can measure, as
/// [`crate::hit::topmost_measured`] takes it: a label's box is a Pango layout, and a turn or
/// a flip places the label by the far side of that box.
#[must_use]
pub fn plan_measured(
    scene: &Scene,
    transform: Transform,
    measure: &dyn Fn(&Object) -> Option<Bounds>,
) -> Option<Command> {
    let mapping = Mapping::of(scene, transform)?;
    let mut commands = Vec::new();

    let after = mapping.base(&scene.base);
    if after != scene.base {
        commands.push(Command::BaseChange { before: scene.base.clone(), after });
    }
    for object in scene.objects() {
        let mut moved = object.clone();
        if mapping.apply_measured(&mut moved, measure(object)) {
            commands.push(Command::Change {
                id: object.id,
                before: Box::new(object.clone()),
                after: Box::new(moved),
            });
        }
    }
    let canvas = mapping.canvas(scene);
    if canvas != scene.canvas {
        commands.push(Command::CanvasChange { before: scene.canvas, after: canvas });
    }
    (!commands.is_empty()).then_some(Command::Batch(commands))
}

#[cfg(test)]
// A failing assertion should panic, so expect() is the right tool here. The
// workspace-wide ban exists to keep panics out of D-Bus handlers, not out of tests.
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::object::Geometry;
    use crate::style::Style;

    fn scene() -> Scene {
        Scene::new(Base::new("base.png", 800.0, 600.0, 1.0))
    }

    fn rect(scene: &mut Scene, bounds: Bounds) -> crate::object::ObjectId {
        let object = Object::new(
            0,
            0,
            Style::default(),
            Geometry::Rect { bounds, filled: false, radius: 6.0 },
        );
        let id = object.id;
        scene.add(object);
        id
    }

    fn apply(scene: &mut Scene, transform: Transform) {
        let command = plan(scene, transform).expect("nothing to do");
        let mut history = crate::command::History::new();
        assert!(history.apply(scene, command), "the scene refused the transform");
    }

    #[test]
    fn a_resize_scales_the_base_the_canvas_and_the_objects() {
        let mut scene = scene();
        let id = rect(&mut scene, Bounds::new(100.0, 200.0, 300.0, 100.0));
        apply(&mut scene, Transform::Resize { width: 400.0, height: 300.0 });
        assert_eq!((scene.base.width, scene.base.height), (400.0, 300.0));
        assert_eq!(scene.canvas, Bounds::new(0.0, 0.0, 400.0, 300.0));
        let Geometry::Rect { bounds, radius, .. } = scene.get(id).expect("gone").geometry else {
            panic!("not a rect")
        };
        assert_eq!(bounds, Bounds::new(50.0, 100.0, 150.0, 50.0));
        assert!((radius - 3.0).abs() < 1e-9, "the corner radius did not follow: {radius}");
    }

    #[test]
    fn a_resize_keeps_the_pixels_and_says_so_in_the_scale() {
        let mut scene = scene();
        apply(&mut scene, Transform::Resize { width: 400.0, height: 300.0 });
        // Half the units, the same pixels: twice the detail per unit.
        assert!((scene.base.scale - 2.0).abs() < 1e-9, "scale: {}", scene.base.scale);
    }

    #[test]
    fn a_quarter_turn_swaps_the_document_and_moves_what_is_on_it() {
        let mut scene = scene();
        // A rect in the top-left corner, ten units in from each edge.
        let id = rect(&mut scene, Bounds::new(10.0, 20.0, 30.0, 40.0));
        apply(&mut scene, Transform::RotateRight);
        assert_eq!((scene.base.width, scene.base.height), (600.0, 800.0));
        assert_eq!(scene.canvas, Bounds::new(0.0, 0.0, 600.0, 800.0));
        let Geometry::Rect { bounds, .. } = scene.get(id).expect("gone").geometry else {
            panic!("not a rect")
        };
        // Clockwise: the top-left corner becomes the top-right, so x is measured from the
        // far edge and the width and height swap.
        assert_eq!(bounds, Bounds::new(600.0 - 60.0, 10.0, 40.0, 30.0));
        assert_eq!(scene.base.orientation, Orientation { quarter: 1, mirrored: false });
    }

    #[test]
    fn four_turns_are_where_you_started() {
        let mut scene = scene();
        let id = rect(&mut scene, Bounds::new(10.0, 20.0, 30.0, 40.0));
        let was = scene.get(id).cloned().expect("gone");
        for _ in 0..4 {
            apply(&mut scene, Transform::RotateRight);
        }
        assert_eq!(scene.get(id), Some(&was));
        assert_eq!(scene.base.orientation, Orientation::UPRIGHT);
        assert_eq!((scene.base.width, scene.base.height), (800.0, 600.0));
    }

    #[test]
    fn a_flip_is_its_own_undo() {
        let mut scene = scene();
        let id = rect(&mut scene, Bounds::new(10.0, 20.0, 30.0, 40.0));
        let was = scene.get(id).cloned().expect("gone");
        apply(&mut scene, Transform::FlipHorizontal);
        let Geometry::Rect { bounds, .. } = scene.get(id).expect("gone").geometry else {
            panic!("not a rect")
        };
        assert_eq!(bounds, Bounds::new(800.0 - 40.0, 20.0, 30.0, 40.0));
        apply(&mut scene, Transform::FlipHorizontal);
        assert_eq!(scene.get(id), Some(&was));
    }

    fn picture(scene: &mut Scene, orientation: Orientation) -> crate::object::ObjectId {
        let geometry = Geometry::Image {
            bounds: Bounds::new(100.0, 50.0, 200.0, 80.0),
            file: "a.png".to_owned(),
            orientation,
        };
        let object = Object::new(0, 0, Style::default(), geometry);
        let id = object.id;
        scene.add(object);
        id
    }

    fn lies(scene: &Scene, id: crate::object::ObjectId) -> (Bounds, Orientation) {
        let Geometry::Image { bounds, orientation, .. } = scene.get(id).expect("gone").geometry
        else {
            panic!("not a picture")
        };
        (bounds, orientation)
    }

    /// Every way a picture can already lie, through every operation: each of its pixels ends
    /// up where the operation moves the document point it was at.
    #[test]
    fn an_inserted_picture_turns_and_flips_with_what_is_around_it() {
        use Transform::{FlipHorizontal, FlipVertical, RotateLeft, RotateRight};
        let resize = Transform::Resize { width: 400.0, height: 900.0 };
        // Where a pixel of the picture, as a fraction of it, is in the document.
        let at = |(bounds, orientation): (Bounds, Orientation), u: f64, v: f64| {
            let (width, height) = (bounds.width, bounds.height);
            let (tw, th) = if orientation.swaps_axes() { (height, width) } else { (width, height) };
            let inside = orientation.place(Point::new(u * tw, v * th), width, height);
            Point::new(bounds.x + inside.x, bounds.y + inside.y)
        };
        for quarter in 0..4 {
            for mirrored in [false, true] {
                for transform in [RotateLeft, RotateRight, FlipHorizontal, FlipVertical, resize] {
                    let start = Orientation { quarter, mirrored };
                    let mut scene = scene();
                    let id = picture(&mut scene, start);
                    let before = lies(&scene, id);
                    let mapping = Mapping::of(&scene, transform).expect("a mapping");
                    apply(&mut scene, transform);
                    let after = lies(&scene, id);
                    for (u, v) in [(0.0, 0.0), (1.0, 0.0), (0.25, 0.75)] {
                        let wanted = mapping.point(at(before, u, v));
                        let got = at(after, u, v);
                        assert!(
                            (wanted.x - got.x).abs() < 1e-9 && (wanted.y - got.y).abs() < 1e-9,
                            "{start:?} {transform:?}: {wanted:?} and not {got:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn four_turns_and_two_flips_leave_a_picture_as_it_was() {
        let mut scene = scene();
        let id = picture(&mut scene, Orientation::UPRIGHT);
        let was = scene.get(id).cloned().expect("gone");
        for _ in 0..4 {
            apply(&mut scene, Transform::RotateRight);
        }
        assert_eq!(scene.get(id), Some(&was));
        for flip in [Transform::FlipHorizontal, Transform::FlipVertical] {
            apply(&mut scene, flip);
            assert_ne!(scene.get(id), Some(&was), "{flip:?} changed nothing");
            apply(&mut scene, flip);
            assert_eq!(scene.get(id), Some(&was), "{flip:?} twice");
        }
    }

    #[test]
    fn a_picture_turned_and_then_flipped_lies_as_the_capture_does() {
        let mut scene = scene();
        let id = picture(&mut scene, Orientation::UPRIGHT);
        apply(&mut scene, Transform::RotateRight);
        apply(&mut scene, Transform::FlipHorizontal);
        assert_eq!(lies(&scene, id).1, scene.base.orientation);
        assert!(!scene.base.orientation.is_upright());
    }

    #[test]
    fn a_mirror_after_a_turn_reflects_the_turn() {
        // The algebra `Orientation::mirror` is about, stated as the group it belongs to:
        // turning then flipping is not flipping then turning.
        let turned_then_flipped = Orientation::UPRIGHT.turned(1).mirror();
        let flipped_then_turned = Orientation::UPRIGHT.mirror().turned(1);
        assert_ne!(turned_then_flipped, flipped_then_turned);
        assert_eq!(turned_then_flipped, Orientation { quarter: 3, mirrored: true });
    }

    #[test]
    fn placing_a_stored_pixel_and_taking_it_back_is_the_identity() {
        // Every one of the eight, on a rectangle whose sides differ so a swapped axis
        // cannot hide.
        let (width, height) = (800.0, 600.0);
        for quarter in 0..4 {
            for mirrored in [false, true] {
                let orientation = Orientation { quarter, mirrored };
                let (tw, th) =
                    if orientation.swaps_axes() { (height, width) } else { (width, height) };
                for point in
                    [Point::new(0.0, 0.0), Point::new(tw, th), Point::new(tw / 4.0, th / 3.0)]
                {
                    let placed = orientation.place(point, width, height);
                    assert!(
                        placed.x >= -1e-9 && placed.x <= width + 1e-9,
                        "{orientation:?} put {point:?} at {placed:?}, outside the document"
                    );
                    assert!(placed.y >= -1e-9 && placed.y <= height + 1e-9, "{placed:?}");
                    let back = orientation.unplace(placed, width, height);
                    assert!(
                        (back.x - point.x).abs() < 1e-9 && (back.y - point.y).abs() < 1e-9,
                        "{orientation:?}: {point:?} -> {placed:?} -> {back:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_quarter_turn_puts_the_stored_images_top_left_at_the_documents_top_right() {
        let turned = Orientation { quarter: 1, mirrored: false };
        assert_eq!(turned.place(Point::new(0.0, 0.0), 600.0, 800.0), Point::new(600.0, 0.0));
    }

    #[test]
    fn a_vertical_flip_is_a_half_turn_and_a_horizontal_one() {
        let mut one = scene();
        let a = rect(&mut one, Bounds::new(10.0, 20.0, 30.0, 40.0));
        apply(&mut one, Transform::FlipVertical);

        let mut two = scene();
        let b = rect(&mut two, Bounds::new(10.0, 20.0, 30.0, 40.0));
        apply(&mut two, Transform::RotateRight);
        apply(&mut two, Transform::RotateRight);
        apply(&mut two, Transform::FlipHorizontal);

        assert_eq!(one.get(a).map(|o| o.geometry.clone()), two.get(b).map(|o| o.geometry.clone()));
        assert_eq!(one.base.orientation, two.base.orientation);
    }

    #[test]
    fn undo_puts_a_rotated_document_back_in_one_step() {
        let mut scene = scene();
        let id = rect(&mut scene, Bounds::new(10.0, 20.0, 30.0, 40.0));
        let was = scene.clone();
        let command = plan(&scene, Transform::RotateLeft).expect("nothing to do");
        let mut history = crate::command::History::new();
        assert!(history.apply(&mut scene, command));
        assert_eq!(history.depth(), 1, "a rotate should be one step");
        assert!(history.undo(&mut scene));
        assert_eq!(scene.base, was.base);
        assert_eq!(scene.canvas, was.canvas);
        assert_eq!(scene.get(id), was.get(id));
    }

    #[test]
    fn a_turn_rotates_a_backgrounds_alignment_and_its_ratio() {
        let mut scene = scene();
        let params = BackgroundParams {
            background: crate::background::Background::Gradient { id: 3 },
            padding: 100.0,
            ratio: Some(crate::background::Ratio::new(16, 9)),
            // Top-left.
            alignment: 0,
            ..BackgroundParams::default()
        };
        let object = Object::new(
            -1,
            0,
            Style::default(),
            Geometry::Background { params, source: Some(scene.base.bounds()), fill: None },
        );
        let id = object.id;
        scene.add(object);
        scene.canvas = crate::background::layout(
            scene.base.bounds(),
            &BackgroundParams {
                background: crate::background::Background::Gradient { id: 3 },
                padding: 100.0,
                ratio: Some(crate::background::Ratio::new(16, 9)),
                alignment: 0,
                ..BackgroundParams::default()
            },
        )
        .canvas;

        apply(&mut scene, Transform::RotateRight);
        let Geometry::Background { params, source, .. } = &scene.get(id).expect("gone").geometry
        else {
            panic!("not a background")
        };
        assert_eq!(params.ratio, Some(crate::background::Ratio::new(9, 16)));
        // Top-left became top-right.
        assert_eq!(params.alignment, 2);
        assert_eq!(source.map(Bounds::normalised), Some(Bounds::new(0.0, 0.0, 600.0, 800.0)));
        // The canvas is whatever the moved parameters lay out, which is the invariant the
        // background tool maintains everywhere else.
        let turned = Bounds::new(0.0, 0.0, 600.0, 800.0);
        assert_eq!(scene.canvas, crate::background::layout(turned, params).canvas);
    }

    /// D191: a plain colour the panel laid out over a crop, with no margin, is laid out
    /// again when the picture turns, like any other background. Its canvas is in the
    /// background's coordinates, and turned as if it were in the picture's it left the
    /// picture behind.
    #[test]
    fn a_plain_colour_over_a_crop_turns_with_the_picture() {
        let mut scene = Scene::new(Base::new("base.png", 400.0, 300.0, 1.0));
        let source = Bounds::new(100.0, 50.0, 200.0, 150.0);
        let color = crate::style::Rgba::new(0.0, 0.5, 0.5, 1.0);
        let params = BackgroundParams {
            background: crate::background::Background::Color { color },
            padding: 0.0,
            ..BackgroundParams::default()
        };
        scene.canvas = crate::background::layout(source, &params).canvas;
        let geometry = Geometry::Background { params, source: Some(source), fill: None };
        scene.add(Object::new(-1, 0, Style::default(), geometry));
        apply(&mut scene, Transform::RotateRight);
        // The crop, turned, is 150 wide and 200 high, and so is the canvas.
        assert_eq!(scene.canvas, Bounds::new(0.0, 0.0, 150.0, 200.0));
    }

    #[test]
    fn a_resize_to_the_same_size_is_not_an_edit() {
        let scene = scene();
        assert!(plan(&scene, Transform::Resize { width: 800.0, height: 600.0 }).is_none());
    }

    #[test]
    fn a_resize_to_nothing_is_refused() {
        let scene = scene();
        assert!(plan(&scene, Transform::Resize { width: 0.0, height: 600.0 }).is_none());
        assert!(plan(&scene, Transform::Resize { width: f64::NAN, height: 600.0 }).is_none());
    }

    #[test]
    fn a_percentage_is_the_size_it_means() {
        let base = Base::new("base.png", 800.0, 600.0, 1.0);
        assert_eq!(
            Transform::percent(&base, 50.0),
            Transform::Resize { width: 400.0, height: 300.0 }
        );
    }

    /// A crop made after a background narrows the export, and a turn keeps it narrowed:
    /// the same part of the picture, turned, rather than the whole padded layout again.
    #[test]
    fn a_turn_keeps_a_crop_made_after_the_background() {
        let mut scene = scene();
        let params = BackgroundParams { padding: 100.0, ..BackgroundParams::default() };
        let geometry =
            Geometry::Background { params, source: Some(scene.base.bounds()), fill: None };
        scene.add(Object::new(-1, 0, Style::default(), geometry));
        // The layout is 1000 × 800 with the picture at (100, 100); the crop keeps the
        // picture's (200, 100) to (600, 400).
        scene.canvas = Bounds::new(300.0, 200.0, 400.0, 300.0);
        apply(&mut scene, Transform::RotateRight);
        // Turned clockwise in the 600 × 800 picture that rect is (200, 200) to (500, 600),
        // and the new layout puts the picture at (100, 100) again.
        assert_eq!(scene.canvas, Bounds::new(300.0, 300.0, 300.0, 400.0));

        // And back: four turns are where the crop started.
        for _ in 0..3 {
            apply(&mut scene, Transform::RotateRight);
        }
        assert_eq!(scene.canvas, Bounds::new(300.0, 200.0, 400.0, 300.0));
    }

    fn label(pos: Point, style: crate::style::TextStyle) -> Object {
        Object::new(
            0,
            0,
            Style::default(),
            Geometry::Text {
                pos,
                text: "Hi".to_owned(),
                style,
                font_size: 24.0,
                align: crate::object::TextAlign::Start,
                width: None,
                tail: None,
                ink: None,
                background: None,
            },
        )
    }

    fn pos_of(scene: &Scene, id: crate::object::ObjectId) -> Point {
        let Geometry::Text { pos, .. } = scene.get(id).expect("gone").geometry else {
            panic!("not a label")
        };
        pos
    }

    /// A flip mirrors an auto-width label by the box the user sees, so its right edge lands
    /// where its left edge was, mirrored; a turn does the same on the other axis.
    #[test]
    fn a_flip_mirrors_a_label_by_its_measured_box() {
        let mut scene = scene();
        let object = label(Point::new(10.0, 50.0), crate::style::TextStyle::Standard);
        let id = object.id;
        scene.add(object);
        // The glyphs as drawn: 30 wide, 29 high.
        let measure = |o: &Object| {
            let Geometry::Text { pos, .. } = o.geometry else { return None };
            Some(Bounds::new(pos.x, pos.y, 30.0, 29.0))
        };
        let command = plan_measured(&scene, Transform::FlipHorizontal, &measure).expect("a flip");
        let mut history = crate::command::History::new();
        assert!(history.apply(&mut scene, command));
        assert_eq!(pos_of(&scene, id), Point::new(800.0 - 10.0 - 30.0, 50.0));

        let command = plan_measured(&scene, Transform::RotateLeft, &measure).expect("a turn");
        assert!(history.apply(&mut scene, command));
        // Counter-clockwise, the label's box (760, 50) 30 × 29 goes to y = 800 - 790.
        assert_eq!(pos_of(&scene, id), Point::new(50.0, 10.0));
    }

    /// A plate stands the box off the glyphs, and the label is placed by the glyphs, so the
    /// mirrored box is the plate's and the glyphs keep their margin inside it.
    #[test]
    fn a_flip_mirrors_a_boxed_label_by_its_plate() {
        let mut scene = scene();
        let object = label(Point::new(110.0, 50.0), crate::style::TextStyle::Box);
        let id = object.id;
        scene.add(object);
        // A plate 8 units round glyphs 30 wide.
        let measure = |o: &Object| {
            let Geometry::Text { pos, .. } = o.geometry else { return None };
            Some(Bounds::new(pos.x - 8.0, pos.y - 8.0, 46.0, 45.0))
        };
        let command = plan_measured(&scene, Transform::FlipHorizontal, &measure).expect("a flip");
        assert!(crate::command::History::new().apply(&mut scene, command));
        // The plate (102 .. 148) mirrors to (652 .. 698), and the glyphs start 8 in.
        assert_eq!(pos_of(&scene, id), Point::new(660.0, 50.0));
    }

    /// Unmeasured, the label is mirrored by the same estimate its bounds make, not by a box
    /// twenty characters wide.
    #[test]
    fn an_unmeasured_label_is_mirrored_by_its_estimate() {
        let mut scene = scene();
        let object = label(Point::new(10.0, 50.0), crate::style::TextStyle::Standard);
        let id = object.id;
        scene.add(object);
        apply(&mut scene, Transform::FlipHorizontal);
        let width = 2.0 * 24.0 * 0.6;
        let pos = pos_of(&scene, id);
        assert!((pos.x - (800.0 - 10.0 - width)).abs() < 1e-9, "{pos:?}");
    }

    /// D192: a turn keeps the crop's fill a background the panel laid out over it keeps, over
    /// the turned rect.
    #[test]
    fn a_turn_keeps_the_crop_s_fill_the_background_kept() {
        let mut scene = Scene::new(Base::new("base.png", 400.0, 300.0, 1.0));
        let source = Bounds::new(0.0, 0.0, 600.0, 300.0);
        let grey = crate::style::Rgba::new(0.5, 0.5, 0.5, 1.0);
        let params = BackgroundParams { padding: 100.0, ..BackgroundParams::default() };
        scene.canvas = crate::background::layout(source, &params).canvas;
        let geometry = Geometry::Background { params, source: Some(source), fill: Some(grey) };
        scene.add(Object::new(-1, 0, Style::default(), geometry));
        apply(&mut scene, Transform::RotateRight);
        let (rect, color) = scene.frame_fill().expect("the turn lost the fill");
        assert_eq!(color, grey);
        assert_eq!((rect.normalised().width, rect.normalised().height), (300.0, 600.0));
        assert_eq!(scene.canvas, Bounds::new(0.0, 0.0, 500.0, 800.0));
    }
}
