// SPDX-License-Identifier: GPL-3.0-or-later

//! `spec/05` §7's bottom bar, and the export behind every button on it.
//!
//! Each action renders the document to a file and then hands that file to the **existing**
//! capture pipeline. That is the whole design, and it is worth stating because the obvious
//! alternative -- an editor that talks to the clipboard and the filename template itself --
//! would be a second implementation of everything `spec/04` §3 already does. The
//! clipboard route, `ACT-07`'s filename template, the `{n}` counter, `last_saved` for
//! "Show in Files": the editor gets all of it by handing over a `CaptureResult` whose
//! `path` points at the render.
//!
//! The editor is not generic over the shell bridge, and it does not need to be. `CaptureFlow`
//! is generic; the four things the bottom bar asks of it are not, so they arrive as
//! [`EditorActions`] -- closures the caller builds from the flow it already holds. That
//! keeps a type parameter out of every widget in this module for the sake of four calls.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::gio;
use gtk::glib;
use octosnap_core::{CaptureResult, Rect, print};
use octosnap_scene::project;
use octosnap_scene::tool::Modifiers;
use octosnap_scene::{Point, Rgba, Scene};
use tracing::{info, warn};

use super::export::Downloaded;
use super::pending::Work;
use super::saved::Asked;
use super::window::{Closing, Editor};

/// `spec/05` §6: "render … at `export_scale`". One document pixel per image pixel.
///
/// The document is already in *physical* pixels -- `Base::new` is handed
/// `rect.width * scale` -- so this is §7's "at document scale, Retina-aware" without any
/// further arithmetic. `spec/05` §11 item 2's 2x export is the same call with 2.0.
pub const EXPORT_SCALE: f64 = 1.0;

/// The most pixels one export may be: a gigapixel, four gigabytes once rendered.
///
/// The longest scrolling capture the stitcher makes, on the widest display, is under half
/// of it. Past it the renderer is asked for memory no machine has spare, and the
/// allocation failing takes the whole app with it -- the cards, the pins and a recording
/// under way -- so an export that large is refused instead.
const MAX_EXPORT_PIXELS: f64 = 1_073_741_824.0;

/// The most pixels a print renders above the document's own. A sheet of A3 at 600 dpi is
/// about this many.
const PRINT_PIXELS: f64 = 64_000_000.0;

/// The size in pixels of a `width` x `height` canvas exported at `scale`, or `None` when
/// that is not a picture: a scale that is not a positive number, or more pixels than
/// [`MAX_EXPORT_PIXELS`].
///
/// A side is never less than one pixel. A strip a few pixels high is still a picture, and
/// its thumbnail -- scaled to 256 on the long side -- rounded the short one to nothing,
/// which is a size the renderer does not take.
pub(super) fn export_extent(width: f64, height: f64, scale: f64) -> Option<(i32, i32)> {
    if !(scale.is_finite() && scale > 0.0 && width > 0.0 && height > 0.0) {
        return None;
    }
    let (wide, high) = ((width * scale).round().max(1.0), (height * scale).round().max(1.0));
    // Neither is NaN here: the scale is finite and the sides are positive.
    if wide * high > MAX_EXPORT_PIXELS {
        return None;
    }
    // Each is at least one, so neither is more than their product.
    #[allow(clippy::cast_possible_truncation)]
    Some((wide as i32, high as i32))
}

/// The scale a `width` x `height` document is rendered at for the printer.
///
/// The capture's own scale where that is affordable, so the marks on a HiDPI capture are
/// drawn as finely as the screen showed them. The document is already one unit per pixel
/// of the picture, so the picture gains nothing from it; a long capture at 200 % was three
/// times its own considerable size in memory for the same page. Never under one: the
/// printer gets every pixel the picture has.
fn print_scale(capture_scale: f64, width: f64, height: f64) -> f64 {
    let wanted = if capture_scale.is_finite() { capture_scale.max(1.0) } else { 1.0 };
    let pixels = width * height;
    if pixels.is_nan() || pixels <= 0.0 {
        return 1.0;
    }
    wanted.min((PRINT_PIXELS / pixels).sqrt()).max(1.0)
}

/// Whether the window's harness actions are installed: `OCTOSNAP_HARNESS=1` in the app's
/// environment, read once. Not a setting, for the reason `OCTOSNAP_KEEP_FRAMES` is not
/// one: no user wants it, and the scripts under `docs/spikes/tools` that drive the editor
/// over D-Bus start the app themselves and can say so (`flatpak run
/// --env=OCTOSNAP_HARNESS=1 …` for a Flatpak). The application's own harness actions
/// that write to a path they are given (`write-report`) ask the same switch.
pub(crate) fn harness() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| harness_switch(std::env::var_os("OCTOSNAP_HARNESS").as_deref()))
}

/// `OCTOSNAP_HARNESS`'s value as on or off: `1` is on, and so is nothing else, so a stray
/// `0`, `false` or empty value cannot open the actions by being present.
fn harness_switch(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|value| value == "1")
}

/// The control on screen under `root` that a user would call `name`: the one with that
/// tooltip, or the number's field beside a label that reads so, which has no tooltip.
fn control_named(root: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    if !root.is_mapped() {
        return None;
    }
    if root.tooltip_text().is_some_and(|tip| tip == name) {
        return Some(root.clone());
    }
    if root.downcast_ref::<gtk::Label>().is_some_and(|label| label.label() == name) {
        let mut beside = root.next_sibling();
        while let Some(widget) = beside {
            if widget.is::<gtk::SpinButton>() {
                return Some(widget);
            }
            beside = widget.next_sibling();
        }
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        if let Some(found) = control_named(&widget, name) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

impl Editor {
    /// The factor an export renders at: the document's own scale, or -- when `spec/08`
    /// §7's `ann-export-scale` says `1x` -- the one that brings a HiDPI capture down to
    /// one file pixel per logical pixel.
    #[must_use]
    pub(super) fn export_scale(&self) -> f64 {
        if crate::settings::export_at_1x() {
            EXPORT_SCALE / self.capture.scale.max(f64::EPSILON)
        } else {
            EXPORT_SCALE
        }
    }
}

/// What [`EditorActions::pins_showing`] is: whether any pin shows one of these files.
pub type PinsShowing = Box<dyn Fn(&[PathBuf]) -> bool>;

/// What the bottom bar needs from the capture flow.
///
/// Closures rather than a trait, because every one of these is `async` behind the scenes
/// and an object-safe async trait needs a boxing crate the workspace does not have. The
/// caller spawns; the editor only decides when.
pub struct EditorActions {
    /// Each output action reports back through a [`Done`], because the editor has to
    /// know whether it worked: a Copy that succeeded is a "Copied" toast and a Save that
    /// succeeded one with the file's name (`spec/13` #6, #10). A failure is the flow's to
    /// notify -- it already does -- and the editor says nothing over it.
    pub copy: Box<dyn Fn(CaptureResult, Done)>,
    pub save: Box<dyn Fn(CaptureResult, Done)>,
    /// `spec/05` §7's Save as… once the *editor* has asked where.
    ///
    /// The editor asks, not the flow, and that changed when the project format arrived:
    /// §7 describes one chooser with a "format selector (PNG/JPG/WebP) **and project
    /// format**", and a project is written by `octosnap_scene::project` rather than by
    /// the capture flow. So the *choice* belongs to the editor and only the image branch
    /// comes back here — which is what keeps §7's filename template, `last saved` and
    /// "Show in Files" working for the half of the choice that is still an image.
    pub save_as_path: Box<dyn Fn(CaptureResult, PathBuf, Done)>,
    /// Synchronous, and answers whether a pin was made -- the pins host says so at once.
    pub pin: Box<dyn Fn(CaptureResult) -> bool>,
    /// `spec/05` §4.11: "A pinned window showing this image updates after crop"
    /// [D 4.7.5], which `spec/05` §11 item 7 ends with.
    ///
    /// The paths are the identity and the capture is the new content: a pin was created
    /// either from the card that opened this editor or from this editor's own Pin button,
    /// so both the original spool path and the render's path have to be offered. Answers
    /// nothing, because the editor does not care how many pins there were.
    pub refresh_pins: Box<dyn Fn(Vec<PathBuf>, CaptureResult)>,
    /// Whether any pin shows one of these files: asked before a crop renders the document
    /// for [`Self::refresh_pins`], so that no pin means no render.
    pub pins_showing: PinsShowing,
    /// `spec/07` §2.1's Copy Text, "from a card/pin/**editor** menu".
    ///
    /// The *rendered* document and not the capture file, because the editor is where the
    /// user cropped to the paragraph they wanted -- reading the original capture would
    /// hand back the whole screen. The read copies to the clipboard for itself, and hands
    /// its outcome back so the editor can say how it went where the user is looking.
    pub recognise: Box<dyn Fn(CaptureResult, ReadDone)>,
    /// `spec/05` §2's pipette "via the extension, from anywhere on screen", through
    /// `spec/10` §3.1's `PickColor`. The editor hands over what to do with the answer:
    /// `Ok(Some)` is a colour, `Ok(None)` the user backing out, and `Err` says whether the
    /// extension simply predates the method -- which is the case the editor falls back to
    /// the canvas pipette from, rather than reporting a fault.
    pub pick_screen_color: Box<dyn Fn(PickDone)>,
    /// What the window left behind when it closed (D108): the capture back in the stack
    /// as a card, or -- after Final Close -- in the history. Called from the window's
    /// close-request, once, with the render already on disk.
    pub closed: Box<dyn Fn(Closed)>,
}

/// How an editor ended (D108).
#[derive(Debug)]
pub enum Closed {
    /// ×, Ctrl+W: the capture goes back to the stack as a card, edits and all.
    Preview(Returned),
    /// Final Close, or a Pin that took the render: no card, and the history keeps it.
    Final(Returned),
}

/// What an editor hands back as it closes.
#[derive(Debug)]
pub enum Returned {
    /// Nothing was changed -- or a pin took the render -- so the capture goes back as the
    /// file it was.
    Unchanged,
    /// The document, rendered as a capture of its own and carried with it.
    Edited(Box<Document>),
    /// A render with nothing to carry: the GIF editor's trim, a capture of its own whose
    /// only edit is what it kept.
    Rendered(Box<CaptureResult>),
}

/// An edited document on its way out of an editor: a render the stack can show, and
/// everything an editor needs to carry on from it.
///
/// The render is a capture in its own right -- `<id>.png` in the spool with its JSON twin
/// -- because from here on it *is* one: a card shows it, Copy and Save hand it over, a
/// drag drops it, and the history files it when its card goes. The rest is what makes
/// the card's Annotate pick up where the × left off rather than on a flattened picture:
/// the capture the document is drawn on, the objects, and the undo stack.
#[derive(Debug)]
pub struct Document {
    pub render: CaptureResult,
    /// Where the render was saved, when the last Save was of exactly this state.
    pub saved_to: Option<PathBuf>,
    /// The capture the editor was opened on: the scene's base image.
    pub capture: CaptureResult,
    pub scene: octosnap_scene::Scene,
    pub history: octosnap_scene::History,
    /// [`Editor`]'s `saved`, so the unsaved dot means the same thing after a reopen as
    /// before it.
    pub saved: super::saved::Saved,
    /// [`Editor`]'s `project`: the document the file holds, and the file (D167).
    pub project: Option<(octosnap_scene::Scene, PathBuf)>,
}

/// How an output action ended: the path it wrote, if it wrote one, or why it failed.
pub type Outcome = Result<Option<PathBuf>, String>;
/// What the editor does with an [`Outcome`] when it arrives.
pub type Done = Box<dyn FnOnce(Outcome)>;
/// What the editor does with a Copy Text read when it has ended.
pub type ReadDone = Box<dyn FnOnce(crate::flow::Outcome)>;

/// How long a toast stays: long enough to read it, and with a button long enough to press
/// it. Both editors' toasts use it.
#[must_use]
pub fn toast_seconds(with_button: bool) -> u32 {
    if with_button { 4 } else { 2 }
}

/// What the screen pipette came back with: a colour, a cancel, or why not.
pub type PickAnswer = Result<Option<Rgba>, PickFailure>;
/// What the editor does with a [`PickAnswer`] when it arrives.
pub type PickDone = Box<dyn FnOnce(PickAnswer)>;

/// Why the shell could not pick a colour.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickFailure {
    /// The extension is running but has no `PickColor`: it is older than this build and
    /// has not been reloaded by a logout yet.
    Unsupported,
    Other(String),
}

impl std::fmt::Debug for EditorActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EditorActions")
    }
}

impl Editor {
    /// Encodes a rendered texture as a PNG, the way `spec/05` §6 asks for.
    ///
    /// > **Export** = render the same node tree offscreen with
    /// > `gsk::Renderer::render_texture(node, bounds)` at `export_scale`, then encode
    /// > (PNG via `png`/`image`, JPEG quality setting, WebP via `libwebp` binding).
    ///
    /// `GdkTexture::save_to_png` was here first and is what the performance fixture
    /// caught: of a 4747 ms export of §11 item 1's 5K document with thirty objects,
    /// **4511 ms was that one call** — the render was 119 ms and the GPU read-back 113 ms.
    /// It compresses at maximum effort and offers no setting to turn that down, which is
    /// the wrong trade for a screenshot: nobody is archiving PNGs of their screen at
    /// maximum entropy density. D54 took the other end, `Compression::Fast`, which only
    /// looks for runs and can leave a picture of text more than twice the size it need be.
    /// A picture that gains by it now gets a little more than that, and which one does is
    /// decided by looking at it (`octosnap_stitch::write_png`, D223).
    ///
    /// The download and the writing are [`Downloaded`]'s, so an export can do them on
    /// two threads.
    pub(crate) fn encode_png(texture: &gtk::gdk::Texture, path: &std::path::Path) -> bool {
        Downloaded::of(texture).is_some_and(|pixels| pixels.write(path).is_some())
    }

    /// `spec/05` §7: "Print | Ctrl+P | GTK print dialog".
    ///
    /// The document rendered with every pixel it has, and at the capture's own scale where
    /// that is affordable ([`print_scale`]), painted onto the page through Cairo. A screenshot is fitted inside the printable area with
    /// its proportions kept and centred; a capture much longer than the page is set to the
    /// page's width and cut over as many pages as it needs (`spec/07` §1 item 6), which
    /// `octosnap_core::print` lays out.
    pub(super) fn print_rendered(self: &Rc<Self>) {
        self.print(None);
    }

    /// The same operation, exported to a PDF instead of shown as a dialog. A print dialog
    /// needs a person; this is how `editor-test.sh` checks the page.
    pub(super) fn print_to_pdf(self: &Rc<Self>, path: &std::path::Path) -> bool {
        self.print(Some(path))
    }

    fn print(self: &Rc<Self>, pdf: Option<&std::path::Path>) -> bool {
        self.commit_text_edit();
        // A paste still being written was asked for first, and belongs on the page.
        self.settle(Work::Picture);
        let (wide, high) =
            self.canvas.scene().map_or((0.0, 0.0), |s| (s.canvas.width, s.canvas.height));
        let scale = print_scale(self.capture.scale, wide, high);
        let Some(texture) = self.canvas.render_texture(scale) else {
            crate::notify::action_failed(&self.app, "Print", "the document could not be rendered");
            return false;
        };
        let Some(surface) = cairo_surface(&texture) else {
            crate::notify::action_failed(&self.app, "Print", "the render could not be read back");
            return false;
        };
        let (width, height) = (f64::from(texture.width()), f64::from(texture.height()));
        let scrolling = self.capture.mode == octosnap_core::CaptureMode::Scrolling;
        // Laid out once the dialog has settled the paper, which `begin-print` is for: the
        // number of pages depends on it.
        let layout: Rc<Cell<Option<print::Layout>>> = Rc::new(Cell::new(None));

        let operation = gtk::PrintOperation::new();
        operation.set_n_pages(1);
        operation.set_embed_page_setup(true);
        let stem = self.capture.path.file_stem().map(|s| s.to_string_lossy().into_owned());
        operation.set_job_name(&format!("OctoSnap {}", stem.unwrap_or_default()));
        {
            let layout = Rc::clone(&layout);
            operation.connect_begin_print(move |operation, context| {
                let planned = print::Layout::new(
                    (width, height),
                    (context.width(), context.height()),
                    scrolling,
                );
                operation.set_n_pages(i32::try_from(planned.pages).unwrap_or(i32::MAX));
                layout.set(Some(planned));
            });
        }
        {
            let layout = Rc::clone(&layout);
            operation.connect_draw_page(move |_, context, page| {
                let cr = context.cairo_context();
                let (page_w, page_h) = (context.width(), context.height());
                if page_w <= 0.0 || page_h <= 0.0 || width <= 0.0 || height <= 0.0 {
                    return;
                }
                let planned = layout.get().unwrap_or_else(|| {
                    print::Layout::new((width, height), (page_w, page_h), scrolling)
                });
                let (x, y) = planned.origin(u32::try_from(page).unwrap_or(0));
                // Each page shows its own part and nothing of its neighbours'.
                cr.rectangle(0.0, 0.0, page_w, page_h);
                cr.clip();
                cr.translate(x, y);
                cr.scale(planned.scale, planned.scale);
                if cr.set_source_surface(&surface, 0.0, 0.0).is_ok()
                    && let Err(e) = cr.paint()
                {
                    warn!("could not paint the page: {e}");
                }
            });
        }
        let action = match pdf {
            Some(path) => {
                operation.set_export_filename(path);
                gtk::PrintOperationAction::Export
            }
            None => gtk::PrintOperationAction::PrintDialog,
        };
        match operation.run(action, Some(&self.window)) {
            Ok(result) => {
                let pages = layout.get().map_or(1, |l| l.pages);
                info!(
                    result = ?result,
                    width,
                    height,
                    pages,
                    pdf = pdf.map(|p| p.display().to_string()).unwrap_or_default(),
                    "print"
                );
                if result == gtk::PrintOperationResult::Apply {
                    let said = match (pdf.and_then(|p| p.file_name()), pages) {
                        (Some(name), 1) => format!("Saved a PDF as {}", name.to_string_lossy()),
                        (Some(name), n) => {
                            format!("Saved a PDF of {n} pages as {}", name.to_string_lossy())
                        }
                        (None, 1) => "Sent to the printer".to_owned(),
                        (None, n) => format!("Sent {n} pages to the printer"),
                    };
                    self.toast(&said, None);
                }
                true
            }
            Err(e) => {
                warn!("print failed: {e}");
                crate::notify::action_failed(&self.app, "Print", &e.to_string());
                false
            }
        }
    }

    /// The document as `objects.json`, written to a path. `spec/05` §11 item 4 compares
    /// two of these for byte identity, and the harness has no other way to see one.
    pub(super) fn dump_objects(&self, path: &std::path::Path) -> bool {
        let Some(scene) = self.canvas.scene() else {
            warn!("no document is open yet; nothing to dump");
            return false;
        };
        match scene.to_objects_json() {
            Ok(json) => match std::fs::write(path, json) {
                Ok(()) => {
                    info!(path = %path.display(), objects = scene.len(), "objects dumped");
                    true
                }
                Err(e) => {
                    warn!(path = %path.display(), "could not write the objects: {e}");
                    false
                }
            },
            Err(e) => {
                warn!("objects.json did not serialise: {e}");
                false
            }
        }
    }

    /// The render, described as a capture so the flow can copy, save or pin it.
    ///
    /// The original capture with three things changed: the path, and the rect and scale --
    /// which matter as soon as `spec/05` §4.11's crop makes the canvas a different size
    /// from the base image (D52). `rect` stays *logical*, as `CaptureResult` documents, so
    /// a pin opens at the right size and the filename template's `{width}` is the number
    /// the user would measure.
    pub(super) fn rendered_capture(&self, scale: f64) -> Option<CaptureResult> {
        let path = self.export_png(scale)?;
        Some(self.described(path, scale, &self.canvas.scene()?))
    }

    /// The capture this editor was opened on, re-described for a render of `scene` at
    /// `scale` that lives at `path`.
    fn described(&self, path: PathBuf, scale: f64, scene: &Scene) -> CaptureResult {
        let base_scale = self.capture.scale.max(f64::EPSILON);
        // The rect stays **logical** whatever the export factor; what the factor changes
        // is the file's own scale. A pin opened on this capture is then the canvas's
        // logical size at any export scale, and `path` is `rect` x `scale` as the
        // struct promises.
        #[allow(clippy::cast_possible_truncation)]
        let rect = Rect {
            x: self.capture.rect.x,
            y: self.capture.rect.y,
            width: (scene.canvas.width / base_scale).round() as i32,
            height: (scene.canvas.height / base_scale).round() as i32,
        };
        // Not the capture's project: the render is of the document as it is now, which
        // only `keep_document` can match to one (D167). Nor its twin: a render filed or
        // trashed with the capture's own twin path took that twin with it, while the
        // capture was still open here, and the history read the capture's rect for a
        // picture that had been cropped since.
        CaptureResult {
            meta_path: path.with_extension("json"),
            path,
            rect,
            scale: base_scale * scale,
            project: None,
            ..self.capture.clone()
        }
    }

    /// [`Self::rendered_capture`] for something that keeps the picture and may open it
    /// again: a pin.
    pub(super) fn rendered_for_pin(&self, scale: f64) -> Option<CaptureResult> {
        self.rendered_capture(scale).map(finished)
    }

    /// Renders the document to a path the caller names.
    ///
    /// Separate from [`Self::export_png`], which writes to the spool for the bottom bar's
    /// own use. This is the export as a *parameter*: any scale, any destination.
    pub(super) fn export_to(&self, scale: f64, path: &std::path::Path) -> bool {
        // `spec/05` §6's third budget: "export of a 5K image with 30 objects <= 400 ms".
        // Timed around the render *and* the encode, because that is what the budget
        // describes -- a caller waits for a file, not for a texture.
        // A paste still being written was asked for first, and belongs in this.
        self.settle(Work::Picture);
        let started = std::time::Instant::now();
        let Some(texture) = self.canvas.render_texture(scale) else {
            warn!("nothing to export");
            return false;
        };
        let rendered = started.elapsed();
        // The two halves are timed apart because the first measurement said 119 ms of
        // render and four and a half *seconds* of something else, and "the encode is
        // slow" and "the GPU read-back is slow" are different problems with different
        // fixes. It was the encode, by 40 to 1.
        let encoded = std::time::Instant::now();
        if !Self::encode_png(&texture, path) {
            return false;
        }
        info!(
            path = %path.display(),
            width = texture.width(),
            height = texture.height(),
            scale,
            render_ms = format!("{:.1}", rendered.as_secs_f64() * 1000.0),
            encode_ms = format!("{:.1}", encoded.elapsed().as_secs_f64() * 1000.0),
            total_ms = format!("{:.1}", started.elapsed().as_secs_f64() * 1000.0),
            budget_ms = "400.0",
            "exported"
        );
        true
    }

    /// `spec/05` §8's project, written from this editor, and `then` once it is.
    ///
    /// The thumbnail is rendered here and passed in as bytes, which is the one thing the
    /// container cannot do for itself: §8 wants "a 256 px preview for file managers" and
    /// only a realised window has a renderer. Everything else about the format is in
    /// `octosnap_scene::project`, where it can be tested without a display.
    ///
    /// **The writing is a worker's.** The archive copies the capture and every inserted
    /// picture and then waits for the disk to have it, which on a busy or a slow disk is
    /// long enough to see, and the window stood still for it. The document and the
    /// thumbnail's pixels are taken now, so what is drawn while the file is written is not
    /// in it and keeps the unsaved dot. A save already under way is finished first, a
    /// close waits for this one ([`Self::settle_pending`]), and a save that fails says so
    /// and leaves the file it would have replaced as it was (`project::write`).
    ///
    /// `spec/05` §7 lists the project beside PNG/JPG/WebP in "Save as…", and saving one is
    /// **persisting the document** in §7's Close sense — more so than an export, since it
    /// is the only form that keeps the objects.
    pub(super) fn save_project(
        self: &Rc<Self>,
        path: &std::path::Path,
        then: impl FnOnce(&Editor) + 'static,
    ) {
        self.commit_text_edit();
        self.settle(Work::Picture);
        self.settle(Work::Project);
        let Some(scene) = self.canvas.scene() else { return };
        let asked = self.asked();
        let started = std::time::Instant::now();
        let thumbnail = self.thumbnail_pixels();
        let created = glib::real_time().unsigned_abs() / 1_000_000;
        let main_ms = started.elapsed().as_secs_f64() * 1000.0;
        let to = path.to_path_buf();
        let document = scene.clone();
        let write = move || {
            // One project at a time: two editors saving to one name would otherwise share
            // the file it is written through.
            static WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _one = WRITES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let thumbnail = thumbnail.as_ref().and_then(Downloaded::png);
            // The picture the document is drawn on now, which a Cut Out has replaced with
            // a file of its own (`ANN-31`): the capture this editor opened on still has
            // the band that was cut, and the manifest describes the picture without it.
            let base = std::path::Path::new(&document.base.file);
            project::write(&to, &document, base, thumbnail.as_deref(), created)
                .map(|()| thumbnail.is_some())
                .map_err(|e| e.to_string())
        };
        let path = path.to_path_buf();
        self.on_worker_then(Work::Project, write, move |editor, written| {
            let written = written.unwrap_or_else(|| Err("the writer stopped".to_owned()));
            match written {
                Ok(thumbnail) => {
                    info!(
                        path = %path.display(),
                        objects = scene.len(),
                        thumbnail,
                        main_ms = format!("{main_ms:.1}"),
                        total_ms = format!("{:.1}", started.elapsed().as_secs_f64() * 1000.0),
                        "project saved"
                    );
                    editor.mark_saved(asked, scene.clone());
                    *editor.project.borrow_mut() = Some((scene, path));
                    then(editor);
                    true
                }
                Err(e) => {
                    warn!(path = %path.display(), "could not write the project: {e}");
                    crate::notify::action_failed(&editor.app, "Save as project", &e);
                    false
                }
            }
        });
    }

    /// `spec/05` §8's "thumbnail.png 256 px preview for file managers", read back from the
    /// renderer for the writer to encode.
    ///
    /// Rendered from the document at whatever scale makes its longest side 256, so a
    /// portrait capture and a landscape one both come out inside the box rather than one
    /// of them being stretched. `None` when the window has no renderer, which is the same
    /// condition every other export has and is not worth failing the save over — a project
    /// without a thumbnail is still a project.
    fn thumbnail_pixels(&self) -> Option<Downloaded> {
        let scene = self.canvas.scene()?;
        let longest = scene.canvas.width.max(scene.canvas.height);
        if longest <= 0.0 {
            return None;
        }
        let scale = (f64::from(project::THUMBNAIL_SIZE) / longest).min(1.0);
        Downloaded::of(&self.canvas.render_texture(scale)?)
    }

    /// The window's own action group (`win.`), for `spec/05` §11 item 2 and for the
    /// export-scale UI §7 implies.
    ///
    /// On the *window* rather than the application, and that is what makes it reachable
    /// without a registry of open editors. GTK exports a window's actions at the window's
    /// own object path -- the same path `Editor::object_path` logs and the same one the
    /// extension is handed for a geometry read -- so a caller that can see the editor can
    /// drive it, and an editor that has closed simply is not there.
    ///
    /// § 11 item 2 is "export at 2x matches the canvas at 100 %", which cannot be checked
    /// at all without a scale that comes from outside. `editor-test.sh` exports both and
    /// compares them.
    ///
    /// Everything but Copy Text is for a harness, and is installed only when the app was
    /// started with `OCTOSNAP_HARNESS=1` ([`harness`]). A window's actions answer any peer
    /// on the session bus, and these write and read whatever paths they are given, render
    /// at whatever scale they are told, and close the window without asking -- none of
    /// which a user's editor should offer to every process that can see it.
    pub(super) fn install_actions(self: &Rc<Self>) {
        // `spec/07` §2.1's Copy Text, on the Copy button's menu.
        let recognise = gio::SimpleAction::new("recognise", None);
        {
            let editor = Rc::downgrade(self);
            recognise.connect_activate(move |_, _| {
                let Some(editor) = editor.upgrade() else { return };
                editor.copy_text();
            });
        }
        self.window.add_action(&recognise);

        if !harness() {
            return;
        }
        let Some(kind) = glib::VariantTy::new("(ds)").ok() else { return };
        let export = gio::SimpleAction::new("export", Some(kind));
        let editor = Rc::downgrade(self);
        export.connect_activate(move |_, parameter| {
            let Some(editor) = editor.upgrade() else { return };
            let Some((scale, path)) = parameter.and_then(|p| p.get::<(f64, String)>()) else {
                warn!("export needs a scale and a path");
                return;
            };
            editor.export_to(scale, std::path::Path::new(&path));
        });
        self.window.add_action(&export);

        // `ANN-33`'s SVG or PDF, by the path's extension, for `editor-test.sh`: the same
        // call Save As makes once the chooser has answered.
        let vector = gio::SimpleAction::new("export-vector", Some(glib::VariantTy::STRING));
        {
            let editor = Rc::downgrade(self);
            vector.connect_activate(move |_, parameter| {
                let Some(editor) = editor.upgrade() else { return };
                let Some(path) = parameter.and_then(|p| p.get::<String>()) else {
                    warn!("export-vector needs a path");
                    return;
                };
                let path = std::path::PathBuf::from(path);
                match super::vector::Vector::of(&path) {
                    Some(format) => editor.export_vector(&path, format, |_, _| {}),
                    None => warn!(path = %path.display(), "export-vector takes .svg or .pdf"),
                }
            });
        }
        self.window.add_action(&vector);

        // `spec/05` §11 item 1 is "open a 5120x2880 capture; add 30 objects including two
        // blurs and a spotlight; drag any object at 60 fps", and it cannot be checked
        // without a thirty-object scene arriving from outside -- exactly the argument
        // above for `export` taking a scale. Thirty gestures driven through the injector
        // would measure the injector.
        //
        // `Canvas::load_objects` deliberately does not touch the history: a fixture is
        // not an edit, and a thirty-deep undo stack before the measurement starts would
        // be a different document from the one §11 item 1 describes.
        let load = gio::SimpleAction::new("load-objects", Some(glib::VariantTy::STRING));
        {
            let editor = Rc::downgrade(self);
            load.connect_activate(move |_, parameter| {
                let Some(editor) = editor.upgrade() else { return };
                let Some(path) = parameter.and_then(|p| p.get::<String>()) else {
                    warn!("load-objects needs a path");
                    return;
                };
                match std::fs::read_to_string(&path) {
                    Ok(json) => match editor.canvas.load_objects(&json) {
                        Some(Ok(objects)) => info!(path = %path, objects, "objects loaded"),
                        Some(Err(e)) => {
                            warn!(path = %path, "objects.json did not parse: {e}");
                        }
                        None => warn!("no document is open yet; nothing to load into"),
                    },
                    Err(e) => warn!(path = %path, "could not read the objects: {e}"),
                }
            });
        }
        self.window.add_action(&load);

        // §6's budget, bracketed. Without a reset the numbers cover every frame since the
        // editor opened -- including the ones that drew an empty canvas while the texture
        // was still uploading, which is the cheapest frame there is and drags the mean
        // below the thing being measured.
        let stats = gio::SimpleAction::new("frame-stats", None);
        {
            let editor = Rc::downgrade(self);
            stats.connect_activate(move |_, _| {
                let Some(editor) = editor.upgrade() else { return };
                let (hits, misses) = editor.canvas.cache_counts();
                match editor.canvas.build_stats() {
                    Some((frames, mean, p95, max)) => {
                        let per_frame = |n: u64| {
                            u64::try_from(frames).map_or(0.0, |f| {
                                #[allow(clippy::cast_precision_loss)]
                                if f == 0 { 0.0 } else { n as f64 / f as f64 }
                            })
                        };
                        info!(
                            frames,
                            mean_ms = format!("{mean:.3}"),
                            p95_ms = format!("{p95:.3}"),
                            max_ms = format!("{max:.3}"),
                            budget_ms = "2.000",
                            hits_per_frame = format!("{:.1}", per_frame(hits)),
                            misses_per_frame = format!("{:.1}", per_frame(misses)),
                            "node build"
                        );
                    }
                    None => info!(frames = 0, "node build"),
                }
                editor.canvas.reset_build_stats();
            });
        }
        self.window.add_action(&stats);

        // `spec/05` §8's project, saved to a path the caller names. Same argument as
        // `export`: §11 item 8 is "save as project -> reopen -> all objects editable;
        // thumbnail present", and neither half is reachable without a path from outside.
        let save_project = gio::SimpleAction::new("save-project", Some(glib::VariantTy::STRING));
        {
            let editor = Rc::downgrade(self);
            save_project.connect_activate(move |_, parameter| {
                let Some(editor) = editor.upgrade() else { return };
                let Some(path) = parameter.and_then(|p| p.get::<String>()) else {
                    warn!("save-project needs a path");
                    return;
                };
                editor.save_project(std::path::Path::new(&path), |_| {});
            });
        }
        self.window.add_action(&save_project);

        // `dump-cursor (tool, path)`: writes one drawing cursor's image as a PNG. A
        // cursor cannot be seen in a nested shell -- its stage has no cursor sprite
        // (`docs/spikes/16`) -- so this is how `editor-test.sh` checks that the drawn
        // cursors (D57) are real images with a glyph in them rather than blank squares.
        let Some(kind) = glib::VariantTy::new("(ss)").ok() else { return };
        let dump = gio::SimpleAction::new("dump-cursor", Some(kind));
        dump.connect_activate(move |_, parameter| {
            let Some((tool, path)) = parameter.and_then(|p| p.get::<(String, String)>()) else {
                return;
            };
            let Some(tool) = octosnap_scene::Tool::ALL.into_iter().find(|t| t.label() == tool)
            else {
                warn!(tool, "dump-cursor: no such tool");
                return;
            };
            let texture = super::cursor::draw_drawing_cursor(tool, 32.0, 32.0 * 0.34, 2.0);
            match texture.save_to_png(&path) {
                Ok(()) => info!(tool = tool.label(), path, "cursor dumped"),
                Err(e) => warn!("could not dump the cursor: {e}"),
            }
        });
        self.window.add_action(&dump);

        // `print-to-file (path)`: §7's Print, exported to a PDF. The dialog needs a person.
        let print = gio::SimpleAction::new("print-to-file", Some(glib::VariantTy::STRING));
        {
            let editor = Rc::downgrade(self);
            print.connect_activate(move |_, parameter| {
                let Some(editor) = editor.upgrade() else { return };
                let Some(path) = parameter.and_then(|p| p.get::<String>()) else {
                    warn!("print-to-file needs a path");
                    return;
                };
                editor.print_to_pdf(std::path::Path::new(&path));
            });
        }
        self.window.add_action(&print);

        // `transform (name)`: `spec/05` §4.12's five, by name.
        //
        // The menu behind §4.11's `Image size` readout is the way a person reaches these,
        // and a menu inside a mode is not something a harness can open: entering crop mode
        // is a keypress, and the row that applies a rotate is a `GtkListBoxRow`. So this
        // is the same argument `dump-window` makes one line down -- without it the only
        // way to check that a rotate moves the arrows with the picture is to be sitting in
        // front of it. It is also the hook a shortcut or `spec/07`'s URL scheme would use
        // if §4.12 ever grows either.
        let transform = gio::SimpleAction::new("transform", Some(glib::VariantTy::STRING));
        {
            let editor = Rc::downgrade(self);
            transform.connect_activate(move |_, parameter| {
                let Some(editor) = editor.upgrade() else { return };
                let Some(name) = parameter.and_then(|p| p.get::<String>()) else {
                    warn!("transform needs a name");
                    return;
                };
                let Some(transform) = named_transform(&name, &editor) else {
                    warn!(name, "not one of spec/05 §4.12's transforms");
                    return;
                };
                editor.apply_transform(transform);
            });
        }
        self.window.add_action(&transform);

        // `add-image (path)`: `spec/05` §4.14's insert, without a pointer to drop with.
        //
        // The path may carry a zone after a `|`, which is how the four edge stitches are
        // reachable: `…/logo.png|left`. Bare means the middle of the picture, which is
        // what the Add image button does.
        let add_image = gio::SimpleAction::new("add-image", Some(glib::VariantTy::STRING));
        {
            let editor = Rc::downgrade(self);
            add_image.connect_activate(move |_, parameter| {
                let Some(editor) = editor.upgrade() else { return };
                let Some(argument) = parameter.and_then(|p| p.get::<String>()) else {
                    warn!("add-image needs a path");
                    return;
                };
                let (path, zone) = argument.split_once('|').unwrap_or((argument.as_str(), "in"));
                editor.add_image_at(std::path::Path::new(path), zone);
            });
        }
        self.window.add_action(&add_image);

        // `highlight (x0,y0,x1,y1[|ctrl])`: §4.7's snap, driven without a pointer.
        //
        // The same argument `transform` makes. The snap only happens inside a drag, and a
        // drag is the one thing a D-Bus harness cannot produce: `GtkGestureDrag` wants
        // real motion events from a real seat. So this builds the `Draft` the pointer
        // would have built, feeds it the two ends of the stroke, and commits it through
        // exactly the path a release takes -- `Draft::object`, `snap_highlighter`,
        // `Command::Add` -- which is the only way to check that the detector is reading
        // the right pixels at the right scale, and still reading them after a rotate.
        // `|ctrl` is the modifier §4.7 uses to skip the snap.
        let highlight = gio::SimpleAction::new("highlight", Some(glib::VariantTy::STRING));
        {
            let editor = Rc::downgrade(self);
            highlight.connect_activate(move |_, parameter| {
                let Some(editor) = editor.upgrade() else { return };
                let Some(argument) = parameter.and_then(|p| p.get::<String>()) else {
                    warn!("highlight needs x0,y0,x1,y1");
                    return;
                };
                let (numbers, held) = argument.split_once('|').unwrap_or((&argument, ""));
                let ends: Vec<f64> =
                    numbers.split(',').filter_map(|n| n.trim().parse().ok()).collect();
                let [x0, y0, x1, y1] = ends[..] else {
                    warn!(argument, "highlight needs four numbers");
                    return;
                };
                let modifiers = Modifiers { ctrl: held.contains("ctrl"), ..Modifiers::default() };
                editor.highlight_between(Point::new(x0, y0), Point::new(x1, y1), modifiers);
            });
        }
        self.window.add_action(&highlight);

        // `trim-shadow`: `spec/08` §2's shadow switch, on whatever is open.
        //
        // The same argument as the three above. The trim runs when a *window* capture is
        // opened, and a window capture needs the shell extension and a window to point
        // at, so on a development machine the path is unreachable -- which is exactly the
        // kind of code that is wrong without anyone finding out. This ignores the mode
        // and not the setting: `window-shadow` still has to be off for anything to
        // happen, because that is the behaviour being checked.
        let trim = gio::SimpleAction::new("trim-shadow", None);
        {
            let editor = Rc::downgrade(self);
            trim.connect_activate(move |_, _| {
                if let Some(editor) = editor.upgrade() {
                    editor.trim_window_shadow();
                }
            });
        }
        self.window.add_action(&trim);

        // `dump-objects (path)`: the document as `objects.json`, for §11 item 4.
        // The window as it looks, chrome included, without a compositor screenshot.
        //
        // `spec/05` §11's list is about the *document*, and `render_texture` already
        // answers for that. This is for the half of the editor the document does not
        // cover: whether §4.13's sidebar laid out, whether a row wrapped, whether an icon
        // resolved. On a real GNOME session `org.gnome.Shell.Screenshot` answers "not
        // allowed", so without this the only way to look at the editor is to be sitting
        // in front of it.
        let dump_window = gio::SimpleAction::new("dump-window", Some(glib::VariantTy::STRING));
        {
            let editor = Rc::downgrade(self);
            dump_window.connect_activate(move |_, parameter| {
                let Some(editor) = editor.upgrade() else { return };
                let Some(path) = parameter.and_then(|p| p.get::<String>()) else {
                    warn!("dump-window needs a path");
                    return;
                };
                let editor_for_dump = Rc::downgrade(&editor);
                // Raised and given a frame first. A `GtkWidgetPaintable` hands back the
                // widget's *last drawn* node tree, and a window the compositor has
                // stopped drawing -- occluded, or never focused -- has none: "the window
                // produced no nodes", which is a blank file rather than a failure anyone
                // would read as one.
                editor.window.present();
                glib::timeout_add_local_once(std::time::Duration::from_millis(120), move || {
                    let Some(editor) = editor_for_dump.upgrade() else { return };
                    match editor.dump_window(std::path::Path::new(&path)) {
                        Some(()) => info!(path, "window dumped"),
                        None => warn!(path, "the window could not be rendered"),
                    }
                });
            });
        }
        self.window.add_action(&dump_window);

        let dump_objects = gio::SimpleAction::new("dump-objects", Some(glib::VariantTy::STRING));
        {
            let editor = Rc::downgrade(self);
            dump_objects.connect_activate(move |_, parameter| {
                let Some(editor) = editor.upgrade() else { return };
                let Some(path) = parameter.and_then(|p| p.get::<String>()) else {
                    warn!("dump-objects needs a path");
                    return;
                };
                editor.dump_objects(std::path::Path::new(&path));
            });
        }
        self.window.add_action(&dump_objects);

        // `find-control (name)`: where a control is in the window, for a harness to click
        // it. The options row and the panels have dozens, and their places change with the
        // tool, the font and the theme.
        let find = gio::SimpleAction::new("find-control", Some(glib::VariantTy::STRING));
        {
            let editor = Rc::downgrade(self);
            find.connect_activate(move |_, parameter| {
                let Some(editor) = editor.upgrade() else { return };
                let name = parameter.and_then(|p| p.get::<String>()).unwrap_or_default();
                let root = editor.window.upcast_ref::<gtk::Widget>();
                match control_named(root, &name).and_then(|control| control.compute_bounds(root)) {
                    #[allow(clippy::cast_possible_truncation)]
                    Some(b) => info!(
                        name,
                        x = b.x() as i32,
                        y = b.y() as i32,
                        width = b.width() as i32,
                        height = b.height() as i32,
                        "control found"
                    ),
                    None => warn!(name, "no such control on screen"),
                }
            });
        }
        self.window.add_action(&find);

        // `close` and `final-close`: the window's two ways out (D108), for a harness that
        // cannot aim at the title bar's × or be sure which window has the keyboard. §11
        // item 10 opens and closes twenty editors with the second, which leaves no cards.
        // `copy` is Ctrl+C, for a harness that has to draw or close while the picture is
        // still being encoded: the next injected key arrives half a second later.
        for (name, run) in [
            ("copy", Editor::copy_rendered as fn(&Rc<Editor>)),
            ("close", Editor::close_to_preview),
            ("final-close", Editor::final_close),
        ] {
            let action = gio::SimpleAction::new(name, None);
            let editor = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(editor) = editor.upgrade() {
                    run(&editor);
                }
            });
            self.window.add_action(&action);
        }

        // `pick-screen-color`: §2's screen pipette without the popover in front of it. The
        // eyedropper button lives in a popover the harness cannot aim at, and the answer
        // is logged either way.
        let pick = gio::SimpleAction::new("pick-screen-color", None);
        {
            let editor = Rc::downgrade(self);
            pick.connect_activate(move |_, _| {
                let Some(editor) = editor.upgrade() else { return };
                (editor.actions.pick_screen_color)(Box::new(|answer| match answer {
                    Ok(Some(color)) => info!(color = color.to_hex(), "pipette sampled screen"),
                    Ok(None) => info!("pipette cancelled"),
                    Err(PickFailure::Unsupported) => {
                        warn!(
                            "the shell has no PickColor yet; log out once to load the new extension"
                        );
                    }
                    Err(PickFailure::Other(reason)) => warn!(reason, "pipette failed"),
                }));
            });
        }
        self.window.add_action(&pick);
    }

    /// `spec/07` §2.1's Copy Text from the editor.
    ///
    /// Reads the **rendered** document at 1x, which is two decisions. Rendered, because
    /// the crop and the redactions are the point: a user who blacked out a password does
    /// not want it back through the text menu. And 1x, because the recogniser wants pixels
    /// and not logical units -- `spec/07` §2.2's detector upscales what it is given, so
    /// handing it the document's own resolution is handing it everything there is.
    pub(super) fn copy_text(self: &Rc<Self>) {
        let Some(capture) = self.rendered_capture(EXPORT_SCALE) else {
            crate::notify::action_failed(
                &self.app,
                "Copy Text",
                "the document could not be rendered",
            );
            return;
        };
        self.toast("Reading the text…", None);
        let editor = Rc::downgrade(self);
        let app = self.app.clone();
        (self.actions.recognise)(
            capture,
            Box::new(move |outcome| match editor.upgrade() {
                Some(editor) => editor.toast_read(&outcome),
                // Closed while it read: the notification is the one place left to say it.
                None => {
                    crate::notify::capture_outcome(&app, &outcome, true);
                }
            }),
        );
    }

    /// How a Copy Text read ended, in the editor rather than in a notification: the user
    /// asked from here and is looking here (`spec/13` #6). The buttons are the
    /// notification's -- **Show** for the text, **Install…** for a missing pack, which
    /// opens Settings at the packs and finishes this read once one is in (D171).
    fn toast_read(&self, outcome: &crate::flow::Outcome) {
        let Some(toast) = crate::notify::read_toast(outcome) else { return };
        let title = toast.title().map(String::from).unwrap_or_default();
        let button = toast.button_label().map(String::from).unwrap_or_default();
        info!(title, button, "toast");
        self.toasts.add_toast(toast);
    }

    /// `spec/05` §1: "actions at bottom".
    ///
    /// §1's reading of the reference: "The bottom bar carries the zoom percentage as a menu
    /// on the left, the **Drag Me** handle centred with grip glyphs on both sides, and four
    /// output icons on the right." Three groups spread across the bar, in an
    /// `adw::WrapBox` rather than the `GtkCenterBox` that was here: with Final Close the
    /// buttons alone are wider than D57's 683 px -- the bar was already 694 px at its
    /// minimum before it, so a window tiled to half a 1366 px screen pushed Save off the
    /// edge -- and a wrap box puts them on a second line instead, right-aligned under the
    /// handle, the way the toolbar at the top already wraps (D108).
    pub(super) fn build_bottom_bar(self: &Rc<Self>) -> gtk::Widget {
        let bar = adw::WrapBox::new();
        bar.set_child_spacing(8);
        bar.set_line_spacing(6);
        bar.set_justify(adw::JustifyMode::Spread);
        bar.set_justify_last_line(true);
        bar.set_margin_start(12);
        bar.set_margin_end(12);
        bar.set_margin_top(6);
        bar.set_margin_bottom(6);

        let start = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        start.append(&self.build_zoom_menu());
        // `ANN-30`'s list of the marks, beside the zoom: both are about seeing the document.
        start.append(&self.build_layers_toggle());
        // The document's size in physical pixels, which used to be the window's subtitle
        // and is more use beside the zoom it is the 100 % of.
        let (w, h) = self.capture.rect.to_physical(self.capture.scale);
        self.size.set_label(&format!("{w} × {h}"));
        self.size.add_css_class("dim-label");
        self.size.add_css_class("numeric");
        start.append(&self.size);
        // `spec/13` #11: the marks that have not left the editor, as a dot. Hidden until
        // there are any; `refresh_unsaved` shows it.
        start.append(&self.unsaved);
        bar.append(&start);

        bar.append(&self.build_drag_button());

        let end = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        // On the right of its line whichever line that is: alone on a second line, a
        // group left to itself would sit at the start.
        end.set_halign(gtk::Align::End);
        // Icons, every one (D198): the owner asked for the bar's words to become icons,
        // and an icon row reads at a glance where five labels had to be read. Each says
        // its name in its tooltip, with its key, and to a screen reader.
        //
        // The user's own name for it (2026-09-23), and the one close that leaves no card:
        // a clock, for the history it files the capture in, where the title bar's ×
        // leaves a card.
        let final_close = bar_button(
            "document-open-recent-symbolic",
            "Final Close",
            "Final Close: close without a preview card, filed in the history (Ctrl+Shift+W)",
        );
        {
            let editor = Rc::downgrade(self);
            final_close.connect_clicked(move |_| {
                if let Some(editor) = editor.upgrade() {
                    editor.final_close();
                }
            });
        }
        end.append(&final_close);
        // Apart from the outputs, by a rule: it leaves the editor, they do not
        // (`spec/13` #4).
        let rule = gtk::Separator::new(gtk::Orientation::Vertical);
        rule.set_margin_start(6);
        rule.set_margin_end(6);
        rule.set_margin_top(6);
        rule.set_margin_bottom(6);
        end.append(&rule);
        // §7's list, minus the ones whose feature is not here: Upload is M7, Share and
        // OCR are Tier 2/3. A button that only writes to the journal is indistinguishable
        // from a broken one.
        let print = bar_button("document-print-symbolic", "Print", "Print (Ctrl+P)");
        {
            let editor = Rc::downgrade(self);
            print.connect_clicked(move |_| {
                if let Some(editor) = editor.upgrade() {
                    editor.print_rendered();
                }
            });
        }
        end.append(&print);

        let pin = bar_button(
            "view-pin-symbolic",
            "Pin",
            "Pin it to the screen and close (Ctrl+Shift+P); Alt keeps the editor",
        );
        {
            let editor = Rc::downgrade(self);
            pin.connect_clicked(move |_| {
                if let Some(editor) = editor.upgrade() {
                    let keep = editor.alt_held();
                    editor.pin_rendered(keep);
                }
            });
        }
        end.append(&pin);

        let save_as = bar_button(
            "document-save-as-symbolic",
            "Save As",
            "Save as…: choose where to put it (Ctrl+Shift+S)",
        );
        {
            let editor = Rc::downgrade(self);
            save_as.connect_clicked(move |_| {
                if let Some(editor) = editor.upgrade() {
                    editor.save_rendered_as();
                }
            });
        }
        end.append(&save_as);

        // A split button rather than a sixth plain one. `spec/07` §2.1 wants Copy Text
        // "from a card/pin/editor menu", and the editor had no menu of any kind -- while
        // the bar was already wide enough to wrap at the window's own minimum. Hanging the
        // text read off Copy costs no width and puts it where its neighbour is.
        let copy = adw::SplitButton::builder()
            .icon_name("edit-copy-symbolic")
            .tooltip_text("Copy the picture (Ctrl+C)")
            .dropdown_tooltip("More ways to copy")
            .build();
        copy.upcast_ref::<gtk::Widget>()
            .update_property(&[gtk::accessible::Property::Label("Copy")]);
        {
            let editor = Rc::downgrade(self);
            copy.connect_clicked(move |_| {
                if let Some(editor) = editor.upgrade() {
                    editor.copy_rendered();
                }
            });
        }
        let menu = gio::Menu::new();
        menu.append(Some("Copy Text"), Some("win.recognise"));
        copy.set_menu_model(Some(&menu));
        end.append(&copy);

        let save = bar_button("document-save-symbolic", "Save", "Save (Ctrl+S)");
        save.add_css_class("suggested-action");
        {
            let editor = Rc::downgrade(self);
            save.connect_clicked(move |_| {
                if let Some(editor) = editor.upgrade() {
                    editor.save_rendered();
                }
            });
        }
        end.append(&save);
        bar.append(&end);

        bar.upcast()
    }

    /// `spec/05` §1's "zoom percentage as a menu on the left".
    ///
    /// The label follows the canvas through `connect_zoom_changed`, so a wheel zoom, a
    /// key, and a refit on resize all update it; the menu offers §9's two named zooms and
    /// a ladder of fixed ones. The canvas keeps the document in view at every one of them
    /// (`Canvas::constrain_origin`), so none of these can strand the picture off-screen.
    fn build_zoom_menu(self: &Rc<Self>) -> gtk::Widget {
        let button = gtk::MenuButton::builder()
            .label(zoom_label(self.canvas.zoom()))
            .tooltip_text("Zoom (Ctrl+scroll, Ctrl+0 fits, Ctrl+1 is 100 %)")
            .build();
        button.add_css_class("numeric");
        button.set_width_request(80);

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        let entries: [(&str, Option<f64>); 7] = [
            ("Fit to window", None),
            ("25 %", Some(0.25)),
            ("50 %", Some(0.5)),
            ("100 %", Some(1.0)),
            ("200 %", Some(2.0)),
            ("400 %", Some(4.0)),
            ("800 %", Some(8.0)),
        ];
        for (text, _) in entries {
            let row = gtk::ListBoxRow::new();
            let label = gtk::Label::new(Some(text));
            label.set_xalign(0.0);
            label.set_margin_start(8);
            label.set_margin_end(8);
            label.set_margin_top(4);
            label.set_margin_bottom(4);
            row.set_child(Some(&label));
            list.append(&row);
        }
        {
            let editor = Rc::downgrade(self);
            list.connect_row_activated(move |list, row| {
                let Some(editor) = editor.upgrade() else { return };
                let index = usize::try_from(row.index()).unwrap_or(0);
                match entries.get(index).map(|(_, zoom)| *zoom) {
                    Some(None) => editor.canvas.glide_to_fit(editor.follow_view()),
                    Some(Some(zoom)) => {
                        let centre = (
                            f64::from(editor.canvas.width()) / 2.0,
                            f64::from(editor.canvas.height()) / 2.0,
                        );
                        editor.canvas.zoom_smoothly(zoom, centre, editor.follow_view());
                    }
                    None => return,
                }
                if let Some(popover) = list.ancestor(gtk::Popover::static_type()) {
                    popover.downcast_ref::<gtk::Popover>().map(gtk::Popover::popdown);
                }
            });
        }
        self.hang_popover(&button, &gtk::Popover::builder().child(&list).build());
        {
            let button = button.clone();
            self.canvas.connect_zoom_changed(move |zoom| button.set_label(&zoom_label(zoom)));
        }
        button.upcast()
    }

    /// `spec/05` §7: "Drag the *rendered* result (as PNG file) to any app".
    ///
    /// The render happens at drag-begin and not before: a bar built at startup would
    /// export an unannotated document, and re-exporting on every edit would encode a PNG
    /// per stroke. The same reasoning the cards use for their own drag source.
    fn build_drag_button(self: &Rc<Self>) -> gtk::Widget {
        // §1's "Drag Me handle centred with grip glyphs on both sides", in icons (D198):
        // the picture between two grips, which says "pick this up" without a word.
        let face = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        for icon in
            ["list-drag-handle-symbolic", "image-x-generic-symbolic", "list-drag-handle-symbolic"]
        {
            let image = gtk::Image::from_icon_name(icon);
            if icon.starts_with("list-") {
                image.add_css_class("dim-label");
            }
            face.append(&image);
        }
        let button = gtk::Button::builder().child(&face).build();
        button.set_tooltip_text(Some("Drag me: drag the picture into another app"));
        button.update_property(&[gtk::accessible::Property::Label("Drag the picture")]);
        let source = gtk::DragSource::new();
        source.set_actions(gtk::gdk::DragAction::COPY);
        {
            let editor = Rc::downgrade(self);
            source.connect_prepare(move |_, _, _| {
                let editor = editor.upgrade()?;
                editor.commit_text_edit();
                let path = editor.export_png(editor.export_scale())?;
                let file = gio::File::for_path(&path);
                // Order is the contract, as it is for a card: a file first, so a file
                // manager gets a file, and the picture second for apps that want pixels.
                let mut providers = vec![gtk::gdk::ContentProvider::for_value(&file.to_value())];
                // The file's own bytes, as a card offers them (D200). A texture here was
                // the document rendered a second time, and encoded back to a PNG by GTK
                // when it was dropped.
                match std::fs::read(&path) {
                    Ok(bytes) => providers.push(gtk::gdk::ContentProvider::for_bytes(
                        "image/png",
                        &glib::Bytes::from_owned(bytes),
                    )),
                    Err(e) => warn!(path = %path.display(), "could not read the export: {e}"),
                }
                Some(gtk::gdk::ContentProvider::new_union(&providers))
            });
        }
        button.add_controller(source);
        button.upcast()
    }

    /// `spec/05` §7: "Copies the rendered image (at document scale, Retina-aware) + file".
    ///
    /// And stays open, which is [P→V] against §7's "closes unless Alt held" (D108). The
    /// close was `spec/09` §1's "invoke → act → vanish", and on hardware it read as the
    /// editor throwing the document away the moment it was copied -- "when I CTRL+C, dont
    /// close it" (2026-09-23). Copying is often the middle of the work -- paste it, look,
    /// fix an arrow, copy again -- and the window is one click from gone either way.
    pub(super) fn copy_rendered(self: &Rc<Self>) {
        self.commit_text_edit();
        let asked = self.asked();
        self.output("Copy", move |editor, weak, capture, scene| {
            (editor.actions.copy)(
                capture,
                Box::new(move |outcome| {
                    let Some(editor) = weak.upgrade() else { return };
                    if outcome.is_err() {
                        return;
                    }
                    editor.mark_saved(asked, scene);
                    editor.toast("Copied", None);
                }),
            );
        });
    }

    /// The document at the export's scale, handed to `deliver` once its file is written:
    /// the capture that describes the file, and the document it is a picture of, taken
    /// when the output was asked for. `what` names the output if there is no render.
    fn output(
        self: &Rc<Self>,
        what: &'static str,
        deliver: impl FnOnce(&Editor, Weak<Editor>, CaptureResult, Scene) + 'static,
    ) {
        // A paste still being written was asked for first, and belongs in this.
        self.settle(Work::Picture);
        let scale = self.export_scale();
        let scene = self.canvas.scene();
        let weak = Rc::downgrade(self);
        self.export_then(scale, move |editor, path| {
            let (Some(path), Some(scene)) = (path, scene) else {
                crate::notify::action_failed(
                    &editor.app,
                    what,
                    "the document could not be rendered",
                );
                return;
            };
            let capture = editor.described(path, scale, &scene);
            deliver(editor, weak, capture, scene);
        });
    }

    /// `spec/05` §7: "Saves in place … or to the default folder with the template".
    ///
    /// The window stays: §7 gives Alt another meaning here ("Alt bypasses the dialog"),
    /// so it cannot also mean "keep the window", and a save is often the middle of a
    /// session rather than its end. The toast names the file and offers `spec/04` §7's
    /// "Show in Files", which is the app's `reveal-last` -- the flow has just recorded
    /// this path as the last saved.
    pub(super) fn save_rendered(self: &Rc<Self>) {
        self.commit_text_edit();
        let asked = self.asked();
        self.output("Save", move |editor, weak, capture, scene| {
            (editor.actions.save)(
                capture,
                Box::new(move |outcome| {
                    let Some(editor) = weak.upgrade() else { return };
                    if let Ok(path) = outcome {
                        editor.mark_saved_to(asked, scene, path.as_deref());
                        editor.toast_saved(path.as_deref());
                    }
                }),
            );
        });
    }

    /// One "Saved as …" toast, with *Show in Files* when there is a file to show.
    fn toast_saved(&self, path: Option<&std::path::Path>) {
        match path.and_then(|p| p.file_name()) {
            Some(name) => self.toast(
                &format!("Saved as {}", name.to_string_lossy()),
                Some(("Show in Files", "app.reveal-last")),
            ),
            None => self.toast("Saved", None),
        }
    }

    /// Renders the whole window to a PNG. The `dump-window` action's body.
    fn dump_window(&self, path: &std::path::Path) -> Option<()> {
        let (width, height) = (self.window.width(), self.window.height());
        if width <= 0 || height <= 0 {
            return None;
        }
        let Some(renderer) = self.window.native().and_then(|native| native.renderer()) else {
            warn!("dump-window: the window has no renderer");
            return None;
        };
        let paintable = gtk::WidgetPaintable::new(Some(&self.window));
        let snapshot = gtk::Snapshot::new();
        paintable.snapshot(&snapshot, f64::from(width), f64::from(height));
        let Some(node) = snapshot.to_node() else {
            warn!(width, height, "dump-window: the window produced no nodes");
            return None;
        };
        #[allow(clippy::cast_precision_loss)]
        let bounds = gtk::graphene::Rect::new(0.0, 0.0, width as f32, height as f32);
        let texture = renderer.render_texture(&node, Some(&bounds));
        if let Err(why) = texture.save_to_png(path) {
            warn!(path = %path.display(), "dump-window: {why}");
            return None;
        }
        Some(())
    }

    /// A short confirmation inside the editor (`spec/05` §10's "Copy/Save success toast";
    /// `spec/13` #6). Two seconds -- the table's 1.5 s rounded up to the unit `AdwToast`
    /// counts in -- and one line in the log, which is how the harness sees it.
    ///
    /// Four with a button: two seconds is time to read a word, not to find a button and
    /// reach it with the pointer.
    pub(super) fn toast(&self, title: &str, button: Option<(&str, &str)>) {
        let toast = adw::Toast::new(title);
        toast.set_timeout(toast_seconds(button.is_some()));
        if let Some((label, action)) = button {
            toast.set_button_label(Some(label));
            toast.set_action_name(Some(action));
        }
        info!(title, button = button.map(|b| b.0).unwrap_or_default(), "toast");
        self.toasts.add_toast(toast);
    }

    /// Whether Alt is down right now, for Pin: "closes unless Alt held" (D61) has to be
    /// read at the click, and a `clicked` signal carries no modifiers.
    pub(super) fn alt_held(&self) -> bool {
        gtk::prelude::WidgetExt::display(&self.window)
            .default_seat()
            .and_then(|seat| seat.keyboard())
            .is_some_and(|keyboard| {
                keyboard.modifier_state().contains(gtk::gdk::ModifierType::ALT_MASK)
            })
    }

    /// `spec/05` §7: "File chooser with format selector (PNG/JPG/WebP) and project format".
    ///
    /// The editor owns this chooser rather than delegating it, because the project format
    /// is not something the capture flow can write: it is a document, not a rendering. So
    /// the filter decides which of two entirely different things happens, and the image
    /// branch hands the chosen path back to the flow so §7's filename template, `last
    /// saved` and "Show in Files" all keep working.
    ///
    /// The **name** decides, not the filter, and that is deliberate: a chooser's filter is
    /// a hint about what to show, and a user who types `notes.octosnap` under the PNG
    /// filter has said what they want more clearly than the dropdown has.
    pub(super) fn save_rendered_as(self: &Rc<Self>) {
        self.commit_text_edit();
        let images = gtk::FileFilter::new();
        images.set_name(Some("Image"));
        images.add_mime_type("image/png");
        images.add_mime_type("image/jpeg");
        images.add_mime_type("image/webp");
        // `ANN-33`'s two (D184): the marks as vectors over the picture.
        let vectors = gtk::FileFilter::new();
        vectors.set_name(Some("Vector image (SVG or PDF)"));
        vectors.add_mime_type("image/svg+xml");
        vectors.add_mime_type("application/pdf");
        vectors.add_suffix("svg");
        vectors.add_suffix("pdf");
        let projects = gtk::FileFilter::new();
        projects.set_name(Some("OctoSnap project"));
        projects.add_pattern(&format!("*.{}", project::EXTENSION));
        projects.add_pattern(&format!("*.{}", project::LEGACY_EXTENSION));
        projects.add_mime_type(project::MIME_TYPE);

        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&images);
        filters.append(&vectors);
        filters.append(&projects);

        let stem = self
            .capture
            .path
            .file_stem()
            .map_or_else(|| "Screenshot".to_owned(), |s| s.to_string_lossy().into_owned());
        // `shot-format`'s extension, which the flow then writes (D164); the name the user
        // ends up with is what decides.
        let format = crate::capture_flow().map(|flow| flow.image_format()).unwrap_or_default();
        let dialog = gtk::FileDialog::builder()
            .title("Save As")
            .initial_name(format!("{stem}.{}", format.extension()))
            .filters(&filters)
            .default_filter(&images)
            .modal(false)
            .build();

        let editor = Rc::downgrade(self);
        let window = self.window.clone();
        glib::spawn_future_local(async move {
            let chosen = dialog.save_future(Some(&window)).await;
            let Some(editor) = editor.upgrade() else { return };
            let path = match chosen {
                Ok(file) => match file.path() {
                    Some(path) => path,
                    None => {
                        warn!("the chooser returned a file with no path");
                        return;
                    }
                },
                // Dismissed, which is not a failure.
                Err(e) => {
                    info!("the save chooser was dismissed: {e}");
                    return;
                }
            };

            // Numbered as it starts, not as it ends: an SVG or a project can end after
            // an output asked for later.
            let asked = editor.asked();
            if let Some(format) = super::vector::Vector::of(&path) {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                editor.export_vector(&path, format, move |editor, written| {
                    // The marks have left the editor, as a Copy's have; but the card a
                    // close leaves behind does not take the file for its picture (D184).
                    if let Some(scene) = written {
                        editor.mark_saved(asked, scene);
                        editor.toast(&format!("Saved as {}", name.unwrap_or_default()), None);
                    } else {
                        crate::notify::action_failed(
                            &editor.app,
                            "Save as",
                            &format!("the {} could not be written", format.name()),
                        );
                    }
                });
                return;
            }
            if project::is_project(&path) {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                editor.save_project(&path, move |editor| {
                    editor
                        .toast(&format!("Saved the project as {}", name.unwrap_or_default()), None);
                });
                return;
            }
            editor.output("Save as", move |editor, weak, capture, scene| {
                (editor.actions.save_as_path)(
                    capture,
                    path,
                    Box::new(move |outcome| {
                        let Some(editor) = weak.upgrade() else { return };
                        if let Ok(path) = outcome {
                            editor.mark_saved_to(asked, scene, path.as_deref());
                            editor.toast_saved(path.as_deref());
                        }
                    }),
                );
            });
        });
    }

    /// `spec/05` §7: "Pin the rendered result at the capture location".
    ///
    /// Closes unless Alt is held: the pin *is* the result, on the screen where the picture
    /// came from, and the editor has handed the marks over (D61). §7 says nothing either
    /// way, so this is [P] and the card's own Pin -- which closes the card, D47 -- is the
    /// precedent. The close is a final one (D108): the pin holds the render now, and a
    /// card with the same picture beside it would be the capture in two places.
    pub(super) fn pin_rendered(self: &Rc<Self>, keep: bool) {
        self.commit_text_edit();
        let Some(capture) = self.rendered_capture(self.export_scale()).map(finished) else {
            crate::notify::action_failed(&self.app, "Pin", "the document could not be rendered");
            return;
        };
        let Some(scene) = self.canvas.scene() else { return };
        if !(self.actions.pin)(capture) {
            return;
        }
        self.mark_saved(self.asked(), scene);
        if keep {
            self.toast("Pinned", None);
        } else {
            info!("pinned; the editor closes");
            self.closing.set(Closing::Pinned);
            self.window.close();
        }
    }

    /// The number of an output being asked for, to be handed back to [`Self::mark_saved`].
    pub(super) fn asked(&self) -> Asked {
        self.saved.borrow_mut().ask()
    }

    /// Remembers that `scene` has left the editor, for the unsaved dot.
    ///
    /// The document that was rendered, taken when the action started, and not the one on
    /// the canvas when it ends: a save is written by a future -- an async copy, or a JPEG
    /// or WebP encoded on a worker (D164) -- and a mark made while it runs is not in the
    /// file (D168).
    pub(super) fn mark_saved(&self, asked: Asked, scene: Scene) {
        self.saved.borrow_mut().mark(asked, scene);
        self.refresh_unsaved();
    }

    /// [`Self::mark_saved`], and where to: a card the editor leaves behind for exactly
    /// this document is a card whose picture is already on disk, and offers Trash rather
    /// than a second Save (D47).
    fn mark_saved_to(&self, asked: Asked, scene: Scene, path: Option<&std::path::Path>) {
        self.saved.borrow_mut().mark_to(asked, scene, path);
        self.refresh_unsaved();
    }

    /// Whether marks exist that have not left the editor -- §7's Close question, asked
    /// without closing.
    ///
    /// Asked of the document rather than the undo depth (D168): a capture with nothing on
    /// it has nothing to lose however deep the history is -- a rectangle drawn and deleted
    /// is two steps and no mark -- and a Save, an undo and a new mark is back at the saved
    /// depth with a mark that never left.
    pub(super) fn has_unsaved(&self) -> bool {
        let Some(scene) = self.canvas.scene() else { return false };
        !self.untouched_as(&scene) && !self.saved.borrow().holds(&scene)
    }

    /// The unsaved indicator (`spec/13` #11): a dot beside the document size and a
    /// leading bullet on the window's title, which is where the shell's overview and
    /// task switcher show it -- the editor's own title bar carries the tools instead.
    pub(super) fn refresh_unsaved(&self) {
        let unsaved = self.has_unsaved();
        // Its own flag: `is_visible` is false for anything in a window not yet shown (D199).
        if self.unsaved.get_visible() != unsaved {
            tracing::debug!(unsaved, "unsaved indicator");
        }
        self.unsaved.set_visible(unsaved);
        self.window.set_title(Some(if unsaved { "• Annotate" } else { "Annotate" }));
    }

    /// `spec/05` §7's Close, Ctrl+W: the window goes and the capture goes back to the
    /// stack as a card (D108) -- which is what the title bar's × does too, through the
    /// same close-request.
    pub(super) fn close_to_preview(self: &Rc<Self>) {
        self.closing.set(Closing::ToPreview);
        self.window.close();
    }

    /// Final Close, Ctrl+Shift+W: the window goes and leaves no card behind (D108).
    ///
    /// No question first, and that is the point of the button rather than a gap in it.
    /// §7's Close asked "Discard the annotations?" because closing threw them away; here
    /// nothing is thrown away -- the capture, and a render of the document if there is
    /// one, go where every closed card goes, the history -- so there is nothing to ask.
    pub(super) fn final_close(self: &Rc<Self>) {
        self.closing.set(Closing::Final);
        self.window.close();
    }

    /// What the window leaves behind (D108), from its close-request, exactly once.
    ///
    /// `spec/05` §7 made Close a question -- "prompts only if unsaved and the capture is
    /// not otherwise persisted" -- and a question was the wrong shape for what the user
    /// asked for on 2026-09-23: "closing the editor with X just re-adds it as a preview
    /// with all its editing done within it". So closing never discards and never asks. An
    /// untouched document goes back as the capture it was; an edited one as a render that
    /// is a capture of its own, carrying the document -- objects, undo stack and all --
    /// so the card's Annotate picks up exactly where this left off.
    ///
    /// Answers whether the window may go. The one time it may not is an edited document
    /// whose render could not be made -- a spool that will not take the file, a window with
    /// no renderer: the first close is refused and says so, because going on would leave
    /// the capture without the marks, and the same document closed again is let through.
    pub(super) fn hand_back(self: &Rc<Self>) -> bool {
        if self.handed_back.get() {
            return true;
        }
        // Whatever is half-done lands or goes first: a text box being typed into is part
        // of the document, and a crop that was never applied is not.
        if self.text_editing() {
            self.commit_text_edit();
        }
        self.cancel_crop();
        // A picture being pasted lands, and a project being saved is written, while the
        // window is here. Where that failed the window stays, once: closing over a save
        // that did not happen would take the marks from where they can be saved again.
        if !self.settle_pending() {
            self.closing.set(Closing::ToPreview);
            self.toast("Not everything could be written. Close again to close anyway.", None);
            return false;
        }
        // A Copy or a Save still being encoded is delivered while the window is here, and
        // the file it wrote is this document's if nothing was drawn since.
        self.settle_export();
        let closing = self.closing.get();
        let returned = if closing == Closing::Pinned || self.untouched() {
            Returned::Unchanged
        } else if let Some(document) = self.keep_document() {
            Returned::Edited(Box::new(document))
        } else {
            let scene = self.canvas.scene();
            if *self.refused_on.borrow() != scene {
                warn!("the annotations could not be rendered; the editor stays open");
                *self.refused_on.borrow_mut() = scene;
                // Back to what the title bar's own button means, whichever close this was.
                self.closing.set(Closing::ToPreview);
                self.toast(
                    "The annotations could not be kept. Close again to go on without them.",
                    None,
                );
                return false;
            }
            crate::notify::action_failed(
                &self.app,
                "Close",
                "the annotations could not be rendered, so the capture went back without them",
            );
            Returned::Unchanged
        };
        self.handed_back.set(true);
        info!(?closing, edited = matches!(returned, Returned::Edited(_)), "editor closing");
        (self.actions.closed)(match closing {
            Closing::ToPreview => Closed::Preview(returned),
            Closing::Final | Closing::Pinned => Closed::Final(returned),
        });
        true
    }

    /// Leaves the document in the spool as [`Self::hand_back`] would, when the app or the
    /// session ends with the window open (D222). There is no card for it any more: the next
    /// start files it in the history, as it does every capture that lost its card.
    ///
    /// Nothing is asked and nothing is shown. A document that a Save or its project holds as
    /// it stands is on the disk already.
    pub(super) fn keep_marks(self: &Rc<Self>) {
        if self.handed_back.get() {
            return;
        }
        if self.text_editing() {
            self.commit_text_edit();
        }
        self.cancel_crop();
        let Some(scene) = self.canvas.scene() else { return };
        let held = self.saved.borrow().file_of(&scene).is_some()
            || self.project.borrow().as_ref().is_some_and(|(saved, _)| *saved == scene);
        if held || self.untouched_as(&scene) {
            return;
        }
        if self.keep_document().is_some() {
            self.handed_back.set(true);
            info!("the app ends with this editor open: its picture goes into the history");
        } else {
            warn!("the app ends with this editor open, and its marks could not be kept");
        }
    }

    /// The document as a capture of its own, and the document itself (D108).
    ///
    /// The render goes into the spool beside every other capture rather than beside the
    /// one it was drawn on: a project's base image lives in the cache, and a capture the
    /// janitor cannot see is a capture nothing ever files. It is described as the capture
    /// it came from, with the four fields that would make it act like a fresh one cleared
    /// -- no fly-in, no plan, no window to trim a shadow off -- and Shift set, which
    /// `spec/05` §4.13 reads as "skip the automatic background": this picture already has
    /// whatever background the document had, and one restored from the history and opened
    /// again must not get a second.
    fn keep_document(&self) -> Option<Document> {
        let spool = crate::history::History::default_spool();
        if let Err(e) = std::fs::create_dir_all(&spool) {
            warn!(spool = %spool.display(), "could not create the spool: {e}");
            return None;
        }
        let path = spool.join(format!("{}.png", octosnap_core::capture::fresh_id()));
        let scale = self.export_scale();
        let scene = self.canvas.scene()?;
        // A Copy or a Save of the document as it stands has written this picture already,
        // and a copy of that file is it.
        let copied = self.exports.holding(&scene, scale).is_some_and(|export| {
            std::fs::copy(&export, &path)
                .inspect_err(|e| warn!("could not copy the export, rendering instead: {e}"))
                .is_ok()
                // Asked again: another editor on this capture may have put its own
                // picture under the name while this one was being copied.
                && self.exports.holding(&scene, scale).is_some()
        });
        if !copied {
            let texture = self.canvas.render_texture(scale)?;
            if !Self::encode_png(&texture, &path) {
                return None;
            }
        }
        let render = finished(self.described(path, scale, &scene));
        let depth = self.history.borrow().depth();
        // The project only when it holds what this picture shows: Annotate on the card or
        // in the history opens it in place of the picture, and an older state would lose
        // the marks made since (D167).
        let project = self.project.borrow().clone();
        let held = project.as_ref().filter(|(saved, _)| *saved == scene);
        let render = CaptureResult { project: held.map(|(_, path)| path.clone()), ..render };
        crate::import::write_twin(&render);
        let saved = self.saved.borrow().clone();
        let saved_to = saved.file_of(&scene).map(std::path::Path::to_path_buf);
        info!(
            path = %render.path.display(),
            depth,
            saved = saved_to.is_some(),
            copied,
            "the document went back as a render"
        );
        Some(Document {
            render,
            saved_to,
            capture: self.capture.clone(),
            scene,
            history: std::mem::take(&mut *self.history.borrow_mut()),
            saved,
            project,
        })
    }
}

/// A render described as a picture that is finished, for whatever keeps it and may open it
/// again -- a card, the history, a pin. The four fields that would make it act like a fresh
/// capture are cleared: no fly-in, no plan, no window to trim a shadow off; and Shift is
/// set, which `spec/05` §4.13 reads as "skip the automatic background", because this
/// picture already has whatever background the document had.
fn finished(described: CaptureResult) -> CaptureResult {
    CaptureResult {
        mode: match described.mode {
            octosnap_core::CaptureMode::Window => octosnap_core::CaptureMode::Area,
            mode => mode,
        },
        confirmed_at: None,
        animation_ms: 0,
        requested_action: None,
        modifiers: super::window::SHIFT_MASK,
        ..described
    }
}

/// A rendered texture as a Cairo image surface, for the printer.
///
/// `B8g8r8a8Premultiplied` is Cairo's `ARGB32` on a little-endian machine, which is what
/// lets the bytes be handed over without a conversion pass. Premultiplied is right here
/// and wrong for the PNG encoder -- see `encode_png` -- because Cairo composites
/// premultiplied and PNG stores straight.
fn cairo_surface(texture: &gtk::gdk::Texture) -> Option<gtk::cairo::ImageSurface> {
    let (bytes, stride) = {
        let mut downloader = gtk::gdk::TextureDownloader::new(texture);
        downloader.set_format(gtk::gdk::MemoryFormat::B8g8r8a8Premultiplied);
        downloader.download_bytes()
    };
    let stride = i32::try_from(stride).ok()?;
    gtk::cairo::ImageSurface::create_for_data(
        bytes.to_vec(),
        gtk::cairo::Format::ARgb32,
        texture.width(),
        texture.height(),
        stride,
    )
    .inspect_err(|e| warn!("could not wrap the render for printing: {e}"))
    .ok()
}

/// "63 %", the way the reference writes it (`39%` on the bottom bar of `annotate-editor.png`).
fn zoom_label(zoom: f64) -> String {
    format!("{:.0} %", zoom * 100.0)
}

/// One of `spec/05` §4.12's transforms by name, with `resize` reading its size from the
/// name itself: `resize:1280x720`, or `resize:50%`.
fn named_transform(name: &str, editor: &Editor) -> Option<octosnap_scene::transform::Transform> {
    use octosnap_scene::transform::Transform;
    if let Some(size) = name.strip_prefix("resize:") {
        let base = editor.canvas.scene()?.base;
        if let Some(percent) = size.strip_suffix('%') {
            return Some(Transform::percent(&base, percent.parse().ok()?));
        }
        let (width, height) = size.split_once('x')?;
        return Some(Transform::Resize {
            width: width.parse().ok()?,
            height: height.parse().ok()?,
        });
    }
    Some(match name {
        "rotate-left" => Transform::RotateLeft,
        "rotate-right" => Transform::RotateRight,
        "flip-horizontal" => Transform::FlipHorizontal,
        "flip-vertical" => Transform::FlipVertical,
        _ => return None,
    })
}

/// One of the bottom bar's icon buttons (D198): the icon, its name and key as the tooltip,
/// and its name for a screen reader, which an icon alone does not give it. The GIF
/// editor's bar is made of the same.
pub(crate) fn bar_button(icon: &str, name: &str, tip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_tooltip_text(Some(tip));
    button.update_property(&[gtk::accessible::Property::Label(name)]);
    button
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_one_turns_the_harness_on() {
        use std::ffi::OsStr;
        assert!(harness_switch(Some(OsStr::new("1"))));
        for off in ["", "0", "true", "yes", " 1"] {
            assert!(!harness_switch(Some(OsStr::new(off))), "{off:?}");
        }
        assert!(!harness_switch(None));
    }

    #[test]
    fn an_export_is_the_canvas_at_its_scale() {
        assert_eq!(export_extent(1920.0, 1080.0, 1.0), Some((1920, 1080)));
        assert_eq!(export_extent(1920.0, 1080.0, 0.5), Some((960, 540)));
        // The app's one rounding rule: 562.5 is 563 in the file.
        assert_eq!(export_extent(450.0, 562.5, 1.0), Some((450, 563)));
    }

    #[test]
    fn a_strip_keeps_a_pixel_on_its_short_side() {
        // A thumbnail of a 3840 x 5 strip: 256 on the long side is a third of a pixel on
        // the short one.
        assert_eq!(export_extent(3840.0, 5.0, 256.0 / 3840.0), Some((256, 1)));
        assert_eq!(export_extent(1.0, 900.0, 1.0 / 3.0), Some((1, 300)));
    }

    #[test]
    fn a_size_that_is_not_a_picture_is_refused() {
        for scale in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(export_extent(800.0, 600.0, scale), None, "scale {scale}");
        }
        assert_eq!(export_extent(0.0, 600.0, 1.0), None);
        assert_eq!(export_extent(800.0, -600.0, 1.0), None);
        assert_eq!(export_extent(f64::NAN, 600.0, 1.0), None);
        // A project's manifest may claim a canvas no memory holds, and a caller of the
        // window's `export` action any scale at all.
        assert_eq!(export_extent(100_000.0, 100_000.0, 1.0), None);
        assert_eq!(export_extent(1920.0, 1080.0, 1e9), None);
        // The longest scrolling capture there is, on an 8K display, is a picture.
        assert_eq!(export_extent(7680.0, 64_000.0, 1.0), Some((7680, 64_000)));
    }

    #[test]
    fn a_print_is_at_the_captures_scale_while_that_is_affordable() {
        // A small HiDPI capture: the marks are drawn as finely as the screen showed them.
        assert!((print_scale(2.0, 800.0, 600.0) - 2.0).abs() < f64::EPSILON);
        // A long one is not rendered at four times its own size...
        let long = print_scale(2.0, 2400.0, 20_000.0);
        assert!((1.0..2.0).contains(&long), "{long}");
        assert!(2400.0 * 20_000.0 * long * long <= PRINT_PIXELS * 1.000_001);
        // ...and never at less than it has.
        assert!((print_scale(2.0, 3840.0, 64_000.0) - 1.0).abs() < f64::EPSILON);
        assert!((print_scale(0.5, 800.0, 600.0) - 1.0).abs() < f64::EPSILON);
        assert!((print_scale(f64::NAN, 800.0, 600.0) - 1.0).abs() < f64::EPSILON);
        assert!((print_scale(2.0, 0.0, 600.0) - 1.0).abs() < f64::EPSILON);
    }
}
