// SPDX-License-Identifier: GPL-3.0-or-later

//! `spec/05` §4.14's "Add image / combine": a picture into the document, by drop or by
//! chooser.
//!
//! > Drop or open an image: inserted as an **image object** with move/resize handles; drop
//! > zones at the four canvas edges extend the canvas and place the image beside the
//! > existing content ("stitch"). Rounded corners and alignment respect the background
//! > tool.
//!
//! Where a picture lands is `octosnap_scene::combine`, tested without a display. What is
//! here is the three things that need one: the file chooser, the `GtkDropTarget` that
//! turns a drag into a zone and a path, and the edit that commits both halves of a stitch
//! -- the object and the canvas it needed -- as one undo step.
//!
//! "Rounded corners and alignment respect the background tool" needs no code, and that is
//! worth saying rather than leaving as an absence: an image object is drawn inside
//! `append_scene`'s picture transform like every other object, so §4.13's rounded clip and
//! its placement already cover it (D89).

use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use octosnap_scene::combine::{self, Zone};
use octosnap_scene::{Bounds, Command, Geometry, Object, Orientation, Point, Style};
use tracing::{info, warn};

use super::export::Downloaded;
use super::pending::Work;
use super::window::Editor;

/// What a drop brought: a file on this machine, pixels with none behind them, or bytes that
/// were offered as a picture's file and are no picture.
enum Dropped {
    File(PathBuf),
    Pixels(gdk::Texture),
    NotAPicture,
}

/// What a file, a paste or a drop that is no picture is answered with.
const NOT_AN_IMAGE: &str = "That file is not an image this editor can read";

/// The picture formats the chooser offers and a drop accepts.
const MIME_TYPES: [&str; 5] = ["image/png", "image/jpeg", "image/webp", "image/avif", "image/gif"];

impl Editor {
    /// §2's "Add image | — | file chooser or drop", beside the background button.
    ///
    /// In the canvas-actions group at the left of the toolbar, which `spec/05` §1 names
    /// outright: "canvas actions (crop, add image, background) in their own group".
    pub(super) fn build_add_image_button(self: &Rc<Self>) -> gtk::Widget {
        let button = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("Add an image — or drop one on the canvas, edges included")
            .build();
        {
            let editor = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(editor) = editor.upgrade() {
                    editor.choose_image();
                }
            });
        }
        button.upcast()
    }

    /// §4.14's "open an image": the chooser, then an insert in the middle of the picture.
    fn choose_image(self: &Rc<Self>) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Images"));
        for mime in MIME_TYPES {
            filter.add_mime_type(mime);
        }
        let dialog = gtk::FileDialog::builder()
            .title("Add an image")
            .default_filter(&filter)
            .modal(true)
            .build();
        let editor = Rc::downgrade(self);
        dialog.open(Some(&self.window), gio::Cancellable::NONE, move |answer| {
            let Some(editor) = editor.upgrade() else { return };
            let Ok(file) = answer else { return };
            let Some(path) = file.path() else { return };
            // The middle of the picture, because a chooser has no pointer to have let go
            // at -- and the object arrives selected with handles on it, so moving it is
            // the next thing the user can do without looking for a menu.
            let centre =
                editor.canvas.scene().map_or(Point::new(0.0, 0.0), |scene| scene.canvas.center());
            editor.insert_image(&path, None, Zone::Inside, centre);
        });
    }

    /// §4.14's drop, with §4.14's four edge zones.
    ///
    /// Installed on the canvas rather than on the window: the zones are positions *in the
    /// document*, and a target on the window would have to undo the toolbar's height to
    /// find out where the pointer was.
    pub(super) fn install_image_drop(self: &Rc<Self>) {
        // Three types, in the order they are preferred: a list because a file manager
        // sends one even for a single file, a file because most other apps send that, and
        // a texture because a browser sends pixels with no file behind them at all. The
        // MIME types they can be read from are added, since another application offers
        // MIME types and not GTypes.
        //
        // An asynchronous target, because a browser offers its image as a URI list *and*
        // as pixels: the URI is `https://`, with no file on this machine behind it, and
        // only once it has been read can the drop fall back to the pixels -- which a
        // synchronous target, finishing the drop as its handler returns, cannot do.
        //
        // The target is given no formats and [`takes`] is asked instead: a Chromium
        // browser on Wayland offers a page's picture under a type with the file's name in
        // it, which no list can hold.
        let formats = gdk::ContentFormatsBuilder::new()
            .add_type(gdk::FileList::static_type())
            .add_type(gio::File::static_type())
            .add_type(gdk::Texture::static_type())
            .build()
            .union_deserialize_mime_types();
        let target = gtk::DropTargetAsync::new(None, gdk::DragAction::COPY);
        target.connect_accept(move |_, drop| takes(&formats, drop.actions(), &drop.formats()));

        {
            let editor = Rc::downgrade(self);
            target.connect_drag_enter(move |_, _, x, y| {
                let Some(editor) = editor.upgrade() else { return gdk::DragAction::empty() };
                editor.canvas.set_drop_zone(Some(editor.zone_at_widget(x, y)));
                gdk::DragAction::COPY
            });
        }
        {
            let editor = Rc::downgrade(self);
            target.connect_drag_motion(move |_, _, x, y| {
                let Some(editor) = editor.upgrade() else { return gdk::DragAction::empty() };
                editor.canvas.set_drop_zone(Some(editor.zone_at_widget(x, y)));
                gdk::DragAction::COPY
            });
        }
        {
            let editor = Rc::downgrade(self);
            target.connect_drag_leave(move |_, _| {
                if let Some(editor) = editor.upgrade() {
                    editor.canvas.set_drop_zone(None);
                }
            });
        }
        {
            let editor = Rc::downgrade(self);
            target.connect_drop(move |_, offer, x, y| {
                let Some(this) = editor.upgrade() else { return false };
                this.canvas.set_drop_zone(None);
                let zone = this.zone_at_widget(x, y);
                let at = this.canvas.to_canvas(x, y);
                // Not held across the reads: an editor closed while a drop is being read
                // is let go, and the drop is refused when it lands.
                drop(this);
                let editor = editor.clone();
                let offer = offer.clone();
                glib::spawn_future_local(async move {
                    let dropped = Self::dropped(&offer).await;
                    match (editor.upgrade(), dropped) {
                        (Some(editor), Some(Dropped::File(path))) => {
                            finish_drop(&offer, editor.insert_image(&path, None, zone, at));
                        }
                        (Some(editor), Some(Dropped::NotAPicture)) => {
                            editor.toast(NOT_AN_IMAGE, None);
                            finish_drop(&offer, false);
                        }
                        (Some(editor), Some(Dropped::Pixels(texture))) => {
                            editor.write_picture(&texture, "dropped", move |editor, written| {
                                let inserted = written.is_some_and(|(path, texture)| {
                                    editor.insert_image(&path, Some(texture), zone, at)
                                });
                                finish_drop(&offer, inserted);
                                inserted
                            });
                        }
                        (_, None) => {
                            warn!("a drop arrived with nothing this editor could read");
                            finish_drop(&offer, false);
                        }
                        (None, Some(_)) => finish_drop(&offer, false),
                    }
                });
                true
            });
        }
        self.canvas.add_controller(target);
    }

    /// §4.14's insert by name, for the `add-image` action: `in`, `left`, `right`, `top`
    /// or `bottom`.
    pub(super) fn add_image_at(self: &Rc<Self>, path: &Path, zone: &str) {
        let zone = match zone {
            "left" => Zone::Left,
            "right" => Zone::Right,
            "top" => Zone::Top,
            "bottom" => Zone::Bottom,
            _ => Zone::Inside,
        };
        let at = self.canvas.scene().map_or(Point::new(0.0, 0.0), |scene| scene.canvas.center());
        self.insert_image(path, None, zone, at);
    }

    /// The zone a widget-space pointer is over.
    fn zone_at_widget(&self, x: f64, y: f64) -> Zone {
        let Some(scene) = self.canvas.scene() else { return Zone::Inside };
        combine::zone_at(scene.canvas, self.canvas.to_canvas(x, y))
    }

    /// What a drop brought, read.
    ///
    /// A file is preferred, so a capture dragged from a card or a pin is referenced rather
    /// than copied; a file with no local path -- the `https://` URI a browser offers beside
    /// its pixels -- is passed over for the pixels when the drop has them too, and then for
    /// a file's bytes offered under its name ([`image_file`]).
    async fn dropped(drop: &gdk::Drop) -> Option<Dropped> {
        let offered = drop.formats().union_deserialize_types();
        let file_type = [gdk::FileList::static_type(), gio::File::static_type()]
            .into_iter()
            .find(|kind| offered.contains_type(*kind));
        if let Some(kind) = file_type {
            match drop.read_value_future(kind, glib::Priority::DEFAULT).await {
                Ok(value) => {
                    if let Some(path) = local_path(&value) {
                        return Some(Dropped::File(path));
                    }
                    info!("the dropped file is not on this machine; trying its pixels");
                }
                Err(e) => info!("could not read the dropped file: {e}"),
            }
        }
        if !offered.contains_type(gdk::Texture::static_type()) {
            let mime = image_file(&drop.formats())?;
            return Self::dropped_file(drop, &mime)
                .await
                .map_err(|e| info!("could not read the dropped picture: {e}"))
                .ok();
        }
        let value = drop
            .read_value_future(gdk::Texture::static_type(), glib::Priority::DEFAULT)
            .await
            .map_err(|e| info!("could not read the dropped pixels: {e}"))
            .ok()?;
        value.get::<gdk::Texture>().ok().map(Dropped::Pixels)
    }

    /// The picture a drop offers as a file's bytes, under the type `mime`: read through,
    /// and decoded on a worker, as GTK decodes the pixels another drop offers.
    async fn dropped_file(drop: &gdk::Drop, mime: &str) -> Result<Dropped, glib::Error> {
        let (stream, _) = drop.read_future(&[mime], glib::Priority::DEFAULT).await?;
        let bytes = gio::MemoryOutputStream::new_resizable();
        let ends =
            gio::OutputStreamSpliceFlags::CLOSE_SOURCE | gio::OutputStreamSpliceFlags::CLOSE_TARGET;
        bytes.splice_future(&stream, ends, glib::Priority::DEFAULT).await?;
        let bytes = bytes.steal_as_bytes();
        let decoded = gio::spawn_blocking(move || gdk::Texture::from_bytes(&bytes)).await;
        Ok(match decoded {
            Ok(Ok(texture)) => Dropped::Pixels(texture),
            Ok(Err(why)) => {
                warn!("the dropped picture would not load: {why}");
                Dropped::NotAPicture
            }
            Err(_) => {
                warn!("the worker decoding the dropped picture failed");
                Dropped::NotAPicture
            }
        })
    }

    /// Pixels with no file, written out so an image object can hold them: a drag out of a
    /// browser or another editor, or a picture pasted from the desktop's clipboard.
    ///
    /// Into the spool beside the capture, which is the app's own cache and is already what
    /// the janitor sweeps -- `spec/10` §3's "images cross the boundary as files" applies
    /// inside the app too, and an image object holds a path and not a texture.
    pub(super) fn picture_file(&self, texture: &gdk::Texture, how: &str) -> Option<PathBuf> {
        let path = self.picture_path(how)?;
        Self::encode_png(texture, &path).then_some(path)
    }

    /// A new name beside the capture for a picture that reached the editor as `how`.
    fn picture_path(&self, how: &str) -> Option<PathBuf> {
        let stem = self.capture.path.file_stem()?.to_string_lossy().into_owned();
        let stamp = glib::real_time();
        Some(self.capture.path.with_file_name(format!("{stem}-{how}-{stamp}.png")))
    }

    /// [`Self::picture_file`] without the wait: the pixels are read back here and encoded
    /// on a worker, some milliseconds a megapixel that the window stays awake for. `then`
    /// gets the file once it is whole, so that nothing names a file that is not there, and
    /// a texture of exactly what is in it, so that it is not read back from the disk.
    fn write_picture(
        self: &Rc<Self>,
        texture: &gdk::Texture,
        how: &str,
        then: impl FnOnce(&Editor, Option<(PathBuf, gdk::Texture)>) -> bool + 'static,
    ) {
        let parts = self.picture_path(how).zip(Downloaded::of(texture));
        let Some((path, pixels, kept)) =
            parts.and_then(|(path, pixels)| pixels.texture().map(|kept| (path, pixels, kept)))
        else {
            then(self, None);
            return;
        };
        let to = path.clone();
        // `editor-test.sh` waits for this to ask for a print while the file is written.
        tracing::debug!(how, "writing a picture");
        self.on_worker_then(
            Work::Picture,
            move || pixels.write(&to).is_some(),
            move |editor, written| then(editor, (written == Some(true)).then_some((path, kept))),
        );
    }

    /// Ctrl+V with nothing on the internal object clipboard: a picture on the desktop's
    /// clipboard goes in as an image object, as a drop in the middle of the canvas would.
    ///
    /// Jakob's law (`spec/13` #3) in the other direction from §4.1's copy: Ctrl+V in an
    /// image editor pastes the image that was copied elsewhere. With neither, nothing
    /// happens, which is what Ctrl+V with an empty clipboard does everywhere else.
    pub(super) fn paste_picture(self: &Rc<Self>) {
        let clipboard = self.window.clipboard();
        // Another application offers MIME types, not GTypes, so the question is whether
        // any of them can be read as a texture -- which is what the union answers. A file
        // is the other answer: OctoSnap copies a GIF as its file (D165), and Files copies
        // any file that way.
        let readable = clipboard.formats().union_deserialize_types();
        let pixels = readable.contains_type(gdk::Texture::static_type());
        if !pixels && !readable.contains_type(gdk::FileList::static_type()) {
            info!("nothing to paste");
            return;
        }
        let editor = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let texture = if pixels {
                match clipboard.read_texture_future().await {
                    Ok(Some(texture)) => texture,
                    Ok(None) => return,
                    Err(why) => {
                        warn!("the clipboard's picture could not be read: {why}");
                        return;
                    }
                }
            } else {
                // The file's picture, written out beside the capture like pixels are: the
                // file on the clipboard is not this editor's to keep, and a GIF's copy goes
                // when the next GIF is copied. A GIF comes in as its first frame, as a
                // dropped one does.
                let Some(file) = crate::import::clipboard_file(&clipboard).await else { return };
                match gdk::Texture::from_filename(&file) {
                    Ok(texture) => texture,
                    Err(why) => {
                        warn!(path = %file.display(), "the clipboard's file would not load: {why}");
                        if let Some(editor) = editor.upgrade() {
                            editor.toast(NOT_AN_IMAGE, None);
                        }
                        return;
                    }
                }
            };
            let Some(editor) = editor.upgrade() else { return };
            editor.write_picture(&texture, "pasted", |editor, written| {
                let Some((path, texture)) = written else {
                    editor.toast("The pasted picture could not be written out", None);
                    return false;
                };
                let centre = editor
                    .canvas
                    .scene()
                    .map_or(Point::new(0.0, 0.0), |scene| scene.canvas.center());
                editor.insert_image(&path, Some(texture), Zone::Inside, centre)
            });
        });
    }

    /// §4.14's insert: one image object, and the canvas a stitch needed. `texture` is the
    /// file's picture where the caller has it, and is read from `path` otherwise; either way
    /// the canvas is given it, so the file is decoded no more than once.
    ///
    /// A picture written on a worker can land while something is being drawn, dragged or
    /// typed. The view and the selection are then left alone: a view that moved would take
    /// the stroke away from the pointer and the text box away from its label.
    ///
    /// Answers whether anything was inserted, which is what a drop reports back.
    fn insert_image(
        &self,
        path: &Path,
        texture: Option<gdk::Texture>,
        zone: Zone,
        at: Point,
    ) -> bool {
        let Some(mut scene) = self.canvas.scene() else { return false };
        let file = path.to_string_lossy().into_owned();
        let read = || {
            gdk::Texture::from_filename(path).inspect(|texture| {
                let (width, height) = (texture.width(), texture.height());
                // Counted by `editor-test.sh`, which expects one a file.
                tracing::debug!(file, width, height, "picture read");
            })
        };
        let texture = match texture.map_or_else(read, Ok) {
            Ok(texture) => texture,
            Err(why) => {
                warn!(path = %path.display(), "the image would not load: {why}");
                self.toast(NOT_AN_IMAGE, None);
                return false;
            }
        };
        let (width, height) = (f64::from(texture.width()), f64::from(texture.height()));
        let Some(insertion) = combine::insert(&scene, zone, at, width, height) else {
            return false;
        };

        let object = Object::new(
            scene.top_z().saturating_add(1),
            super::tools::now_seconds(),
            // No stroke and no shadow: an inserted picture is not a drawn shape, and a
            // shadow under one would be §4.13's job and not this object's.
            Style::new(octosnap_scene::Rgba::new(0.0, 0.0, 0.0, 0.0), 1, false),
            Geometry::Image {
                bounds: insertion.image,
                file: file.clone(),
                orientation: Orientation::UPRIGHT,
            },
        );
        let id = object.id;
        // One step, every part. A stitch that undid to "the canvas is still wide but the
        // picture is gone" would be worse than no undo at all.
        let mut commands = vec![Command::Add(object)];
        commands.extend(insertion.edits);
        if !self.history.borrow_mut().apply(&mut scene, Command::Batch(commands)) {
            return false;
        }
        self.history.borrow_mut().end_gesture();
        self.canvas.adopt_picture(&file, &texture);
        self.canvas.update_scene(scene);
        let mid_work = self.tools.gesture.borrow().is_some()
            || self.crop.drag.get().is_some()
            || self.text_editing();
        if !mid_work {
            self.canvas.center();
            self.canvas.set_selection(vec![id]);
        }
        self.after_edit();
        info!(
            path = %path.display(),
            zone = ?zone,
            bounds = ?Bounds::normalised(insertion.image),
            "added an image"
        );
        true
    }
}

/// Whether the canvas takes a drop: one that allows a copy and offers one of `formats`, or a
/// picture's file under its name. Answering `accept` replaces GTK's own check, which is
/// where the action was looked at: a row of the Layers panel dragged over the canvas allows
/// only a move.
fn takes(
    formats: &gdk::ContentFormats,
    actions: gdk::DragAction,
    offered: &gdk::ContentFormats,
) -> bool {
    actions.contains(gdk::DragAction::COPY)
        && (formats.match_(offered) || image_file(offered).is_some())
}

/// The type under which a drop carries a picture's file whole, as a Chromium browser does on
/// Wayland for an image dragged out of a page: `application/octet-stream;name="photo.jpg"`.
/// It offers no `image/*` type with it, and its URI list names the web address.
///
/// Only the ending of the name is read, so whatever else the name holds, quotes, escapes or
/// dots, makes no difference.
fn image_file(offered: &gdk::ContentFormats) -> Option<glib::GString> {
    offered.mime_types().into_iter().find(|mime| {
        mime.strip_prefix("application/octet-stream;name=").is_some_and(|name| {
            name.trim_matches('"').rsplit_once('.').is_some_and(|(_, ending)| {
                ["png", "jpg", "jpeg", "jfif", "webp", "avif", "gif"]
                    .iter()
                    .any(|kind| ending.eq_ignore_ascii_case(kind))
            })
        })
    })
}

/// Tells the drag's source whether its picture was taken.
fn finish_drop(drop: &gdk::Drop, inserted: bool) {
    drop.finish(if inserted { gdk::DragAction::COPY } else { gdk::DragAction::empty() });
}

/// A dropped file list's first file, or a dropped file, as a path on this machine; `None`
/// for a file with no local path, such as the `https://` URI a browser offers.
fn local_path(value: &glib::Value) -> Option<PathBuf> {
    if let Ok(list) = value.get::<gdk::FileList>() {
        return list.files().into_iter().next()?.path();
    }
    value.get::<gio::File>().ok()?.path()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pictures_file_is_known_by_the_ending_of_its_name() {
        let named = |name: &str| format!("application/octet-stream;name={name}");
        let found = |mime: &str| image_file(&gdk::ContentFormats::new(&[mime]));
        for name in [
            // As Chromium writes it, and without the quotes.
            "\"photo.jpg\"",
            "photo.jpg",
            "\"SCAN.JPEG\"",
            "\"a.b.c.png\"",
            "\"with space.webp\"",
            "\"photo%20one.gif\"",
            "\"say \\\"cheese\\\".avif\"",
            "\"old.jfif\"",
        ] {
            let mime = named(name);
            assert_eq!(found(&mime).as_deref(), Some(mime.as_str()), "{name}");
        }
        for name in ["\"notes.txt\"", "\"photo\"", "\"jpg\"", "\"photo.jpg.exe\"", "\"\""] {
            assert_eq!(found(&named(name)), None, "{name}");
        }
        assert_eq!(found("application/octet-stream"), None);
        assert_eq!(found("text/plain"), None);
    }

    #[test]
    fn a_drop_is_taken_when_it_can_be_copied_and_offers_a_picture() {
        let formats = gdk::ContentFormats::new(&["image/png", "text/uri-list"]);
        let copy = gdk::DragAction::COPY;
        let taken =
            |actions, types: &[&str]| takes(&formats, actions, &gdk::ContentFormats::new(types));
        // A file from a file manager, and a card.
        assert!(taken(copy, &["text/uri-list"]));
        assert!(taken(copy | gdk::DragAction::MOVE, &["text/uri-list", "image/png"]));
        // A picture out of a Chromium browser, among the types it offers with it.
        assert!(taken(copy, &["text/html", "application/octet-stream;name=\"a.jpg\""]));
        assert!(!taken(copy, &["text/plain;charset=utf-8", "text/html"]));
        // A drag that allows no copy, as a row of the Layers panel's does not.
        assert!(!taken(gdk::DragAction::MOVE, &["image/png"]));
        assert!(!taken(gdk::DragAction::MOVE, &["application/octet-stream;name=\"a.png\""]));
    }

    #[test]
    fn a_local_file_is_a_path_and_a_web_address_is_not() {
        let local = gio::File::for_path("/tmp/shot.png");
        assert_eq!(local_path(&local.to_value()), Some(PathBuf::from("/tmp/shot.png")));
        let web = gio::File::for_uri("https://example.com/shot.png");
        assert_eq!(local_path(&web.to_value()), None);
        let list = gdk::FileList::from_array(&[web, local]);
        assert_eq!(local_path(&list.to_value()), None);
    }
}
