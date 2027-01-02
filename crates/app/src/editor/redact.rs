// SPDX-License-Identifier: GPL-3.0-or-later

//! `spec/05` §6's second pass for redactions: the worker, the texture cache and the
//! export path.
//!
//! > on gesture end, rasterize the exact region on a worker thread
//! > (`gio::spawn_blocking`) into a small `MemoryTexture` (this is the export-accurate
//! > version, including randomization) and swap it in. Only the redaction rectangle is
//! > touched, never the whole image.
//!
//! The pixel work is `octosnap_scene::redact`, which has no GTK in it and is tested
//! there. This file is the plumbing around it, and the plumbing has three jobs:
//!
//! 1. **Know when a raster is stale.** `objects.json` carries no revision, and a
//!    redaction's picture depends on more than the redaction: `spec/05` §5.3 has it
//!    "rasterize everything below it at its z", so an image object dragged underneath
//!    changes what it should show. So every redaction has a *key* -- a hash of the object
//!    and of everything beneath it -- recomputed whenever the scene changes, and a raster
//!    is current exactly when it was built for the key the scene now has.
//! 2. **Never block a frame.** The canvas's `snapshot` only *notes* what it wanted and
//!    could not have; an idle after the frame renders the region beneath the redaction
//!    (a GPU pass, clipped to the region) and hands the pixels to a worker. Until the
//!    worker answers, the stale raster stays on screen if there is one -- a redaction
//!    being dragged keeps looking like a redaction -- and the GPU blur preview stands in
//!    when there is none.
//! 3. **Make the export exact.** An export cannot wait for a worker, so before it walks
//!    the tree every redaction whose raster is stale is rasterized inline, bottom-most
//!    first, because a higher redaction samples the lower one's *raster*.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use adw::prelude::*;
use gtk::glib;
use gtk::graphene;
use gtk::subclass::prelude::*;
use octosnap_scene::redact::{self as ops, Inset, Pixels};
use octosnap_scene::{Bounds, Geometry, Object, ObjectId, RedactStyle, Scene};
use tracing::{debug, info, warn};

use super::Canvas;

/// `spec/05` §6: "redaction rasterization <= 50 ms for a 1000x600 region".
pub const BUDGET_MS: f64 = 50.0;

/// The most pixels one raster is allowed to be.
///
/// A redaction over a whole 5K canvas is 14.7 megapixels, and a Gaussian over that in
/// floating point is a quarter of a gigabyte of scratch. Above this the region is
/// rasterized at a lower scale and the GPU stretches it back -- a blur does not mind, and
/// a pixelation's blocks are dozens of pixels wide at that size anyway.
const MAX_PIXELS: f64 = 4_000_000.0;

/// One finished raster.
#[derive(Debug, Clone)]
pub struct Raster {
    /// The key of the inputs it was built from ([`keys_of`]).
    pub key: u64,
    pub texture: gtk::gdk::Texture,
    /// Where it goes, in document units: the object's bounds snapped outward to the pixel
    /// grid it was rendered on, so the texture's pixels land on the canvas's.
    pub bounds: Bounds,
}

/// The rasters of every redaction in the document, and the bookkeeping around them.
#[derive(Default)]
pub struct Rasters {
    ready: RefCell<HashMap<ObjectId, Raster>>,
    /// The key each worker in flight is building for. One per object: a second request
    /// while one is running is answered by re-checking the key when it lands.
    pending: RefCell<HashMap<ObjectId, u64>>,
    /// The current key of every redaction, recomputed when the scene changes rather than
    /// on every frame -- hashing what lies beneath thirty objects per frame would eat the
    /// budget the cache exists to protect.
    keys: RefCell<HashMap<ObjectId, u64>>,
    /// Redactions a frame wanted a current raster for and did not have.
    wanted: RefCell<Vec<ObjectId>>,
    idle_scheduled: Cell<bool>,
    /// How many rasters have been built, for the log.
    built: Cell<u64>,
}

impl std::fmt::Debug for Rasters {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rasters")
            .field("ready", &self.ready.borrow().len())
            .field("pending", &self.pending.borrow().len())
            .field("built", &self.built.get())
            .finish_non_exhaustive()
    }
}

impl Rasters {
    /// The raster to draw for `object` right now, and whether it is the current one.
    ///
    /// A stale raster is still handed back -- continuity beats a flicker to the preview
    /// and back -- but a want is noted so the idle replaces it. Nothing is noted while a
    /// worker is building this redaction's raster, for whatever key: the frame its landing
    /// draws asks again if the document has moved on (D58: one raster in flight).
    pub fn texture_for(&self, object: &Object) -> Option<(Raster, bool)> {
        let key = self.keys.borrow().get(&object.id).copied();
        let ready = self.ready.borrow().get(&object.id).cloned();
        let current = matches!((&ready, key), (Some(raster), Some(key)) if raster.key == key);
        if !current && !self.pending.borrow().contains_key(&object.id) {
            self.wanted.borrow_mut().push(object.id);
        }
        ready.map(|raster| (raster, current))
    }

    /// Recomputes every redaction's key against the scene as it now is, and forgets the
    /// rasters of redactions that are no longer in it.
    pub fn refresh_keys(&self, scene: &Scene) {
        let mut keys = self.keys.borrow_mut();
        *keys = keys_of(scene);
        self.ready.borrow_mut().retain(|id, _| keys.contains_key(id));
    }

    /// A new document: nothing built for the old one applies.
    pub fn clear(&self) {
        self.ready.borrow_mut().clear();
        self.pending.borrow_mut().clear();
        self.keys.borrow_mut().clear();
        self.wanted.borrow_mut().clear();
    }

    /// Whether every redaction's raster is the one its inputs ask for.
    #[must_use]
    pub fn all_current(&self) -> bool {
        let ready = self.ready.borrow();
        self.keys.borrow().iter().all(|(id, key)| ready.get(id).is_some_and(|r| r.key == *key))
    }

    fn take_wanted(&self) -> Vec<ObjectId> {
        let mut wanted = std::mem::take(&mut *self.wanted.borrow_mut());
        wanted.sort_unstable();
        wanted.dedup();
        wanted
    }
}

/// Every redaction's key: everything its picture depends on, folded into one number.
///
/// The object itself (bounds, style, intensity, seed), everything `spec/05` §5.3 puts
/// beneath it in the order it is drawn, the canvas rect (a crop that expands the canvas
/// changes what a background fills), and the base image. The objects go in as their
/// `objects.json`, which is the one serialisation the document already has and the one
/// §11 item 4 compares -- a field that mattered and was left out of it would be a bug in
/// the project format before it was a bug here.
///
/// One walk up the document for all of them, each object serialised once: this runs on
/// every motion of a drag, and asking redaction by redaction what lay beneath it
/// serialised the document below each one again, some eight hundred times a motion with
/// forty redactions.
fn keys_of(scene: &Scene) -> HashMap<ObjectId, u64> {
    let mut keys = HashMap::new();
    let redaction = |object: &Object| matches!(object.geometry, Geometry::Redact { .. });
    let mut left = scene.objects().iter().filter(|object| redaction(object)).count();
    if left == 0 {
        return keys;
    }
    // Everything on the levels passed so far.
    let mut beneath = std::hash::DefaultHasher::new();
    for level in scene.levels() {
        let digests: Vec<u64> = level.iter().map(|object| digest(object)).collect();
        for (object, digest) in level.iter().zip(&digests) {
            if !redaction(object) {
                continue;
            }
            let mut hasher = beneath.clone();
            digest.hash(&mut hasher);
            hash_surroundings(scene, &mut hasher);
            keys.insert(object.id, hasher.finish());
            left -= 1;
        }
        // Nothing above the last redaction is beneath one.
        if left == 0 {
            break;
        }
        for digest in digests {
            digest.hash(&mut beneath);
        }
    }
    keys
}

/// One object's `objects.json`, hashed.
fn digest(object: &Object) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    match serde_json::to_string(object) {
        Ok(json) => json.hash(&mut hasher),
        Err(_) => format!("{object:?}").hash(&mut hasher),
    }
    hasher.finish()
}

/// The canvas and the base image, which every redaction's picture depends on.
fn hash_surroundings(scene: &Scene, hasher: &mut impl Hasher) {
    for value in [scene.canvas.x, scene.canvas.y, scene.canvas.width, scene.canvas.height] {
        value.to_bits().hash(hasher);
    }
    scene.base.file.hash(hasher);
    for value in [scene.base.width, scene.base.height, scene.base.scale] {
        value.to_bits().hash(hasher);
    }
    // A flip or a half turn leaves a redaction in the middle where it was, with other
    // pixels under it (D222).
    (scene.base.orientation.quarter, scene.base.orientation.mirrored).hash(hasher);
}

/// One raster's inputs, gathered on the main thread, run anywhere.
struct Job {
    key: u64,
    style: RedactStyle,
    intensity: f64,
    seed: u64,
    scale: f64,
    source: Pixels,
    inset: Inset,
    bounds: Bounds,
    /// The GPU render and read-back that produced `source`, for the log.
    render_ms: f64,
}

/// What a job produces.
struct Done {
    key: u64,
    style: RedactStyle,
    pixels: Pixels,
    bounds: Bounds,
    render_ms: f64,
    raster_ms: f64,
}

impl Job {
    fn run(self) -> Done {
        let started = std::time::Instant::now();
        let pixels = ops::rasterize(
            self.style,
            self.intensity,
            self.seed,
            self.scale,
            &self.source,
            self.inset,
        );
        Done {
            key: self.key,
            style: self.style,
            pixels,
            bounds: self.bounds,
            render_ms: self.render_ms,
            raster_ms: started.elapsed().as_secs_f64() * 1000.0,
        }
    }
}

/// A rectangle in whole physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PixelRect {
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
}

impl PixelRect {
    /// `bounds` at `scale`, snapped *outward* so no pixel the region touches is missed.
    fn snap(bounds: Bounds, scale: f64) -> Self {
        let b = bounds.normalised();
        #[allow(clippy::cast_possible_truncation)]
        Self {
            x0: (b.x * scale).floor() as i64,
            y0: (b.y * scale).floor() as i64,
            x1: ((b.x + b.width) * scale).ceil() as i64,
            y1: ((b.y + b.height) * scale).ceil() as i64,
        }
    }

    fn inflated(self, by: i64) -> Self {
        Self { x0: self.x0 - by, y0: self.y0 - by, x1: self.x1 + by, y1: self.y1 + by }
    }

    fn intersect(self, other: Self) -> Self {
        Self {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        }
    }

    fn is_empty(self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    fn width(self) -> i64 {
        self.x1 - self.x0
    }

    fn height(self) -> i64 {
        self.y1 - self.y0
    }

    /// Back to document units.
    #[allow(clippy::cast_precision_loss)]
    fn to_bounds(self, scale: f64) -> Bounds {
        Bounds::new(
            self.x0 as f64 / scale,
            self.y0 as f64 / scale,
            self.width() as f64 / scale,
            self.height() as f64 / scale,
        )
    }
}

impl Canvas {
    /// Called at the end of every `snapshot`: if the frame wanted a raster it did not
    /// have, an idle after the frame goes and gets it. Nothing is rendered here -- this
    /// runs inside GTK's own paint.
    pub(super) fn schedule_rasters(&self) {
        let rasters = &self.imp().rasters;
        if rasters.wanted.borrow().is_empty() || rasters.idle_scheduled.replace(true) {
            return;
        }
        let weak = self.downgrade();
        glib::idle_add_local_once(move || {
            let Some(canvas) = weak.upgrade() else { return };
            canvas.imp().rasters.idle_scheduled.set(false);
            for id in canvas.imp().rasters.take_wanted() {
                canvas.start_raster(id, false);
            }
        });
    }

    /// Before an export: every redaction's raster is the one its inputs ask for, built
    /// inline where it is not. Bottom-most first, in `spec/05` §5.3's own order, because a
    /// redaction above another samples the lower one's raster and not its preview.
    pub(super) fn ensure_rasters(&self, scene: &Scene) {
        for object in scene.render_list() {
            if matches!(object.geometry, Geometry::Redact { .. }) {
                self.start_raster(object.id, true);
            }
        }
    }

    /// Whether every redaction is showing its exact raster, for the harness.
    #[must_use]
    pub fn rasters_current(&self) -> bool {
        self.imp().rasters.all_current()
    }

    /// Builds one redaction's raster: on a worker, or inline when `inline`.
    ///
    /// Answers whether the raster is, or is on its way to being, current.
    fn start_raster(&self, id: ObjectId, inline: bool) -> bool {
        let Some(scene) = self.scene() else { return false };
        let Some(object) = scene.get(id).cloned() else { return false };
        let rasters = &self.imp().rasters;
        let Some(key) = rasters.keys.borrow().get(&id).copied() else { return false };
        if rasters.ready.borrow().get(&id).is_some_and(|raster| raster.key == key) {
            return true;
        }
        // One raster in flight for a redaction, however often its key has changed since:
        // each new one cost a render and a read-back on this thread and another worker,
        // on every motion of a drag.
        if !inline && rasters.pending.borrow().contains_key(&id) {
            return true;
        }
        let Some(job) = self.prepare(&object, &scene, key) else { return false };
        if inline {
            let done = job.run();
            self.install(id, done, true);
            return true;
        }
        rasters.pending.borrow_mut().insert(id, key);
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let outcome = gio::spawn_blocking(move || job.run()).await;
            let Some(canvas) = weak.upgrade() else { return };
            canvas.imp().rasters.pending.borrow_mut().remove(&id);
            if let Ok(done) = outcome {
                canvas.install(id, done, false);
            } else {
                warn!("a redaction's worker panicked; the preview stays");
                // What was wanted while it ran was not asked for, so ask for it now. Not
                // for the same inputs: they would panic again, frame after frame.
                if canvas.imp().rasters.keys.borrow().get(&id).is_some_and(|now| *now != key) {
                    canvas.queue_draw();
                }
            }
        });
        true
    }

    /// Puts a finished raster where the next frame will find it.
    fn install(&self, id: ObjectId, done: Done, inline: bool) {
        let rasters = &self.imp().rasters;
        // The scene may have moved on while the worker ran: the object gone, or its
        // inputs changed. A raster for an object that is gone is dropped; one for inputs
        // that have changed is installed anyway -- it is fresher than whatever is there --
        // and the next frame notes the mismatch and asks again.
        let Some(current) = rasters.keys.borrow().get(&id).copied() else {
            debug!("a redaction's raster landed after the redaction left");
            return;
        };
        // Unless the exact one is there already, which an export made while this was
        // being built: an older picture does not go over it.
        if done.key != current && rasters.ready.borrow().get(&id).is_some_and(|r| r.key == current)
        {
            return;
        }
        let (width, height) = (done.pixels.width, done.pixels.height);
        let Ok((w, h)) = i32::try_from(width).and_then(|w| i32::try_from(height).map(|h| (w, h)))
        else {
            return;
        };
        if w == 0 || h == 0 {
            return;
        }
        let texture = gtk::gdk::MemoryTexture::new(
            w,
            h,
            gtk::gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(done.pixels.rgba),
            width * 4,
        );
        rasters.built.set(rasters.built.get() + 1);
        info!(
            style = done.style.label(),
            width,
            height,
            render_ms = format!("{:.1}", done.render_ms),
            raster_ms = format!("{:.1}", done.raster_ms),
            total_ms = format!("{:.1}", done.render_ms + done.raster_ms),
            budget_ms = format!("{BUDGET_MS:.1}"),
            inline,
            stale = done.key != current,
            "redaction rasterized"
        );
        rasters
            .ready
            .borrow_mut()
            .insert(id, Raster { key: done.key, texture: texture.upcast(), bounds: done.bounds });
        self.queue_draw();
    }

    /// Renders what lies beneath the redaction, clipped to its region plus the margin
    /// the style needs, and reads the pixels back.
    ///
    /// The GPU pass, on the main thread, because a renderer belongs to a surface. It is
    /// the same `append_document` the frame and the export use, on a scene holding only
    /// what `spec/05` §5.3 puts beneath this object -- so what a redaction hides is
    /// exactly what was drawn there, an earlier redaction's raster included.
    fn prepare(&self, object: &Object, scene: &Scene, key: u64) -> Option<Job> {
        let Geometry::Redact { bounds, style, intensity, seed } = object.geometry else {
            return None;
        };
        let started = std::time::Instant::now();
        let renderer = self.native().and_then(|native| native.renderer())?;

        // The base image's resolution, capped -- see `MAX_PIXELS`.
        let base_scale = scene.base.scale.max(f64::EPSILON);
        let area = bounds.normalised().width * bounds.normalised().height * base_scale * base_scale;
        let scale =
            if area > MAX_PIXELS { base_scale * (MAX_PIXELS / area).sqrt() } else { base_scale };

        let region = PixelRect::snap(bounds, scale);
        // The canvas in the picture's coordinates, which the redaction's are (D189).
        let canvas = PixelRect::snap(scene.canvas_in_picture(), scale);
        let margin = i64::try_from(ops::margin(style, intensity, scale)).unwrap_or(0);
        let source = region.inflated(margin).intersect(canvas);
        if source.is_empty() || region.is_empty() {
            return None;
        }
        let clamp = |v: i64| usize::try_from(v.max(0)).unwrap_or(0);
        let inset = Inset {
            left: clamp(region.x0 - source.x0),
            top: clamp(region.y0 - source.y0),
            right: clamp(source.x1 - region.x1),
            bottom: clamp(source.y1 - region.y1),
        };

        // Only what is beneath. `Scene::add` keeps the z order, so the walk below draws
        // them as the document does.
        let mut beneath = Scene::new(scene.base.clone());
        beneath.canvas = scene.canvas;
        for id in scene.beneath(object.id) {
            if let Some(below) = scene.get(id) {
                beneath.add(below.clone());
            }
        }

        let origin = source.to_bounds(scale);
        let node = beneath_node(&beneath, origin, scale, |snapshot| {
            self.imp().append_document(snapshot, &beneath);
        });

        #[allow(clippy::cast_precision_loss)]
        let size = graphene::Rect::new(0.0, 0.0, source.width() as f32, source.height() as f32);
        let (width, height) = (clamp(source.width()), clamp(source.height()));
        let pixels = match node {
            Some(node) => {
                let texture = renderer.render_texture(&node, Some(&size));
                download(&texture, width, height)?
            }
            // Nothing drawn there at all: transparent, which is what the export shows.
            None => Pixels::new(width, height),
        };

        Some(Job {
            key,
            style,
            intensity,
            seed,
            scale,
            source: pixels,
            inset,
            bounds: region.to_bounds(scale),
            render_ms: started.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

/// What a redaction's raster is cut from: the document beneath it, drawn by `draw`, in the
/// picture's coordinates at `scale` pixels to the unit, with `origin` at zero.
///
/// In the picture's coordinates, because the redaction's region is in them. Cut from the
/// canvas's, as it was, the raster was of what lay where the redaction would be without a
/// background: a margin up and to the left of it (D189).
fn beneath_node(
    beneath: &Scene,
    origin: Bounds,
    scale: f64,
    draw: impl FnOnce(&gtk::Snapshot),
) -> Option<gtk::gsk::RenderNode> {
    let snapshot = gtk::Snapshot::new();
    #[allow(clippy::cast_possible_truncation)]
    snapshot.scale(scale as f32, scale as f32);
    #[allow(clippy::cast_possible_truncation)]
    snapshot.translate(&graphene::Point::new(-origin.x as f32, -origin.y as f32));
    super::nodes::on_the_canvas(&snapshot, beneath.placement(), draw);
    snapshot.to_node()
}

/// A texture's pixels as straight RGBA8 with no row padding.
fn download(texture: &gtk::gdk::Texture, width: usize, height: usize) -> Option<Pixels> {
    let (bytes, stride) = {
        let mut downloader = gtk::gdk::TextureDownloader::new(texture);
        downloader.set_format(gtk::gdk::MemoryFormat::R8g8b8a8);
        downloader.download_bytes()
    };
    let row = width.checked_mul(4)?;
    let mut rgba = Vec::with_capacity(row.checked_mul(height)?);
    for y in 0..height {
        let start = y.checked_mul(stride)?;
        rgba.extend_from_slice(bytes.get(start..start.checked_add(row)?)?);
    }
    Pixels::from_rgba(width, height, rgba)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use octosnap_scene::{Base, Rgba, Style};

    /// D189: a raster is cut from under its redaction, wherever a background has put the
    /// picture on the canvas. The picture is red to 100 and blue from there, on a margin
    /// of 20: a region at 105 is over the blue, and cut from the canvas's coordinates it
    /// came from 85, in the red.
    ///
    /// Drawn through a `gtk::Snapshot`, which needs a display. In a nested shell, with
    /// `nested-env.sh` sourced: `cargo test -p octosnap-app --bins -- --ignored
    /// a_raster_is_cut`.
    #[gtk::test]
    #[ignore = "draws through GTK, which needs a display"]
    fn a_raster_is_cut_from_under_its_redaction_on_a_background() {
        use super::super::nodes::{Lens, Part, append_object, append_scene};
        use octosnap_scene::background::{Background, BackgroundParams};
        use octosnap_scene::layout;
        let mut rgba = Vec::with_capacity(200 * 100 * 4);
        for _ in 0..100 {
            for x in 0..200 {
                rgba.extend_from_slice(if x < 100 { &[255, 0, 0, 255] } else { &[0, 0, 255, 255] });
            }
        }
        let texture: gtk::gdk::Texture = gtk::gdk::MemoryTexture::new(
            200,
            100,
            gtk::gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(rgba),
            800,
        )
        .upcast();
        let mut scene = Scene::new(Base::new("base.png", 200.0, 100.0, 1.0));
        let params = BackgroundParams {
            padding: 20.0,
            shadow_intensity: 0.0,
            background: Background::Color { color: Rgba::new(0.0, 1.0, 0.0, 1.0) },
            ..BackgroundParams::default()
        };
        scene.canvas = layout(scene.base.bounds(), &params).canvas;
        let geometry = Geometry::Background { params, source: None, fill: None };
        scene.add(Object::new(0, 0, Style::default(), geometry));
        let draw = |snapshot: &gtk::Snapshot, object: &Object| {
            append_object(snapshot, object, &scene, Some(&texture), None, None);
        };
        let node = beneath_node(&scene, Bounds::new(105.0, 40.0, 10.0, 10.0), 1.0, |snapshot| {
            append_scene(snapshot, &scene, Some(&texture), &draw, Part::All, Lens::Drawn);
        })
        .unwrap();
        let mut image =
            gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 10, 10).unwrap();
        {
            let cr = gtk::cairo::Context::new(&image).unwrap();
            node.draw(&cr);
        }
        let stride = usize::try_from(image.stride()).unwrap();
        let data = image.data().unwrap();
        let at = 5 * stride + 5 * 4;
        let pixel = u32::from_ne_bytes(data[at..at + 4].try_into().unwrap());
        assert_eq!(pixel, 0xff00_00ff, "blue, as under the redaction, not {pixel:08x}");
    }

    fn scene() -> Scene {
        Scene::new(Base::new("base.png", 800.0, 600.0, 1.0))
    }

    fn redaction(z: i32, seed: u64) -> Object {
        Object::new(
            z,
            0,
            Style::new(Rgba::new(0.0, 0.0, 0.0, 1.0), 2, false),
            Geometry::Redact {
                bounds: Bounds::new(10.0, 10.0, 100.0, 50.0),
                style: RedactStyle::Pixelate,
                intensity: 0.5,
                seed,
            },
        )
    }

    fn key(scene: &Scene, id: ObjectId) -> u64 {
        keys_of(scene)[&id]
    }

    /// What the keys were before one walk made them all: the redaction, then what
    /// `Scene::beneath` puts under it, asked for this redaction alone.
    fn key_the_long_way(scene: &Scene, id: ObjectId) -> u64 {
        let mut hasher = std::hash::DefaultHasher::new();
        digest(scene.get(id).unwrap()).hash(&mut hasher);
        for below in scene.beneath(id) {
            digest(scene.get(below).unwrap()).hash(&mut hasher);
        }
        hash_surroundings(scene, &mut hasher);
        hasher.finish()
    }

    /// D222: a redaction in the middle of the picture has the same bounds after a flip or
    /// a half turn, and the same file and size under it. Only the way the picture lies says
    /// that its pixels are stale.
    #[test]
    fn a_picture_that_lies_another_way_stales_a_redaction_that_did_not_move() {
        use octosnap_scene::Orientation;
        let mut scene = scene();
        let redaction = redaction(1, 1);
        let id = redaction.id;
        scene.add(redaction);
        let upright = key(&scene, id);
        for (quarter, mirrored) in [(2, false), (0, true), (2, true)] {
            scene.base.orientation = Orientation { quarter, mirrored };
            assert_ne!(key(&scene, id), upright, "{quarter} {mirrored}");
        }
    }

    /// The one walk has each redaction stale exactly when asking about it alone would:
    /// redactions on one level, on top of each other, over pictures on their own level
    /// and under it, beside hidden pictures and under shapes.
    #[test]
    fn one_walk_keys_every_redaction_as_one_at_a_time_would() {
        let image = |z: i32| {
            Object::new(
                z,
                0,
                Style::default(),
                Geometry::Image {
                    bounds: Bounds::new(0.0, 0.0, 40.0, 40.0),
                    file: "other.png".to_owned(),
                    orientation: Default::default(),
                },
            )
        };
        let mut hidden = image(0);
        hidden.hidden = true;
        let shape = Object::new(
            50,
            0,
            Style::default(),
            Geometry::Rect {
                bounds: Bounds::new(5.0, 5.0, 30.0, 30.0),
                filled: false,
                radius: 0.0,
            },
        );
        let mut s = scene();
        for object in [
            redaction(1, 1),
            image(1),
            redaction(1, 2),
            hidden,
            image(2),
            redaction(3, 3),
            redaction(3, 4),
            image(4),
            redaction(5, 5),
            shape,
        ] {
            s.add(object);
        }
        let redactions: Vec<ObjectId> = keys_of(&s).keys().copied().collect();
        assert_eq!(redactions.len(), 5);
        let both = |s: &Scene| -> Vec<(u64, u64)> {
            redactions.iter().map(|id| (key(s, *id), key_the_long_way(s, *id))).collect()
        };
        let before = both(&s);
        let mut staled = 0;
        let ids: Vec<ObjectId> = s.objects().iter().map(|o| o.id).collect();
        for moved in ids {
            let mut changed = s.clone();
            changed.get_mut(moved).unwrap().translate(3.0, 0.0);
            let now = both(&changed);
            for (was, is) in before.iter().zip(&now) {
                assert_eq!(was.0 != is.0, was.1 != is.1, "after moving {moved:?}");
                staled += usize::from(was.0 != is.0);
            }
        }
        assert!(staled > redactions.len(), "moving what lies beneath stales what is above");
    }

    #[test]
    fn a_redaction_is_not_asked_for_again_while_a_worker_is_on_an_older_one() {
        let rasters = Rasters::default();
        let mut s = scene();
        let r = redaction(1, 1);
        let id = r.id;
        s.add(r);
        rasters.refresh_keys(&s);
        let key = rasters.keys.borrow()[&id];
        rasters.pending.borrow_mut().insert(id, key);
        s.get_mut(id).unwrap().translate(5.0, 0.0);
        rasters.refresh_keys(&s);
        assert_ne!(rasters.keys.borrow()[&id], key, "the drag changed what it covers");
        assert!(rasters.texture_for(s.get(id).unwrap()).is_none());
        assert!(rasters.take_wanted().is_empty(), "a second worker for one redaction");
        rasters.pending.borrow_mut().remove(&id);
        rasters.texture_for(s.get(id).unwrap());
        assert_eq!(rasters.take_wanted(), vec![id], "asked for once the first has landed");
    }

    #[test]
    fn the_key_changes_with_the_object_and_with_what_is_beneath_it() {
        let mut s = scene();
        let low = redaction(1, 1);
        let high = redaction(2, 2);
        let (low_id, high_id) = (low.id, high.id);
        s.add(low);
        s.add(high);
        let before = key(&s, high_id);
        // Moving the *lower* redaction changes the upper one's key: §5.3 says it
        // rasterizes what is beneath it.
        s.get_mut(low_id).unwrap().translate(5.0, 0.0);
        let after = key(&s, high_id);
        assert_ne!(before, after);
        // And the lower one's own key did not depend on the upper.
        let low_before = key(&s, low_id);
        s.get_mut(high_id).unwrap().translate(5.0, 0.0);
        assert_eq!(low_before, key(&s, low_id));
    }

    #[test]
    fn the_key_changes_with_the_canvas() {
        let mut s = scene();
        let r = redaction(1, 1);
        let id = r.id;
        s.add(r);
        let before = key(&s, id);
        s.canvas = Bounds::new(-20.0, 0.0, 820.0, 600.0);
        assert_ne!(before, key(&s, id));
    }

    #[test]
    fn snapping_is_outward_and_intersections_clamp() {
        let px = PixelRect::snap(Bounds::new(10.4, 10.6, 99.2, 49.9), 2.0);
        assert_eq!((px.x0, px.y0, px.x1, px.y1), (20, 21, 220, 121));
        let canvas = PixelRect::snap(Bounds::new(0.0, 0.0, 100.0, 100.0), 2.0);
        let clipped = px.inflated(30).intersect(canvas);
        assert_eq!((clipped.x0, clipped.y0, clipped.x1, clipped.y1), (0, 0, 200, 151));
        assert!(PixelRect::snap(Bounds::new(0.0, 0.0, 0.0, 5.0), 1.0).is_empty());
        let back = px.to_bounds(2.0);
        assert!((back.x - 10.0).abs() < 1e-9 && (back.width - 100.0).abs() < 1e-9);
    }

    #[test]
    fn a_want_is_noted_once_per_frame_and_not_while_building() {
        let rasters = Rasters::default();
        let mut s = scene();
        let r = redaction(1, 1);
        let id = r.id;
        s.add(r);
        rasters.refresh_keys(&s);
        let key = *rasters.keys.borrow().get(&id).unwrap();
        assert!(rasters.texture_for(s.get(id).unwrap()).is_none());
        rasters.texture_for(s.get(id).unwrap());
        assert_eq!(rasters.take_wanted(), vec![id]);
        rasters.pending.borrow_mut().insert(id, key);
        assert!(rasters.texture_for(s.get(id).unwrap()).is_none());
        assert!(rasters.take_wanted().is_empty(), "wanted while a worker builds it");
        assert!(!rasters.all_current());
    }

    #[test]
    fn refreshing_the_keys_forgets_departed_redactions() {
        let rasters = Rasters::default();
        let mut s = scene();
        let r = redaction(1, 1);
        let id = r.id;
        s.add(r);
        rasters.refresh_keys(&s);
        assert_eq!(rasters.keys.borrow().len(), 1);
        s.remove(id);
        rasters.refresh_keys(&s);
        assert!(rasters.keys.borrow().is_empty());
        assert!(rasters.all_current(), "nothing to be current about");
    }
}
