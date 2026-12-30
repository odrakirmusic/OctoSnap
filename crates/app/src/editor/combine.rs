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
use octosnap_scene::{Bounds, Command, Geometry, Object, Point, Style};
use tracing::{info, warn};

use super::window::Editor;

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
            editor.insert_image(&path, Zone::Inside, centre);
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
        let formats = gdk::ContentFormatsBuilder::new()
            .add_type(gdk::FileList::static_type())
            .add_type(gio::File::static_type())
            .add_type(gdk::Texture::static_type())
            .build()
            .union_deserialize_mime_types();
        let target = gtk::DropTargetAsync::new(Some(formats), gdk::DragAction::COPY);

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
                    let path = Self::dropped_file(&editor, &offer).await;
                    let inserted = match (editor.upgrade(), path) {
                        (Some(editor), Some(path)) => editor.insert_image(&path, zone, at),
                        (_, None) => {
                            warn!("a drop arrived with nothing this editor could read");
                            false
                        }
                        (None, Some(_)) => false,
                    };
                    offer.finish(if inserted {
                        gdk::DragAction::COPY
                    } else {
                        gdk::DragAction::empty()
                    });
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
        self.insert_image(path, zone, at);
    }

    /// The zone a widget-space pointer is over.
    fn zone_at_widget(&self, x: f64, y: f64) -> Zone {
        let Some(scene) = self.canvas.scene() else { return Zone::Inside };
        combine::zone_at(scene.canvas, self.canvas.to_canvas(x, y))
    }

    /// A drop as a file on disk, writing one out when the drop was only pixels.
    ///
    /// A file is preferred, so a capture dragged from a card or a pin is referenced rather
    /// than copied; a file with no local path -- the `https://` URI a browser offers beside
    /// its pixels -- is passed over for the pixels when the drop has them too.
    async fn dropped_file(editor: &std::rc::Weak<Self>, drop: &gdk::Drop) -> Option<PathBuf> {
        let offered = drop.formats().union_deserialize_types();
        let file_type = [gdk::FileList::static_type(), gio::File::static_type()]
            .into_iter()
            .find(|kind| offered.contains_type(*kind));
        if let Some(kind) = file_type {
            match drop.read_value_future(kind, glib::Priority::DEFAULT).await {
                Ok(value) => {
                    if let Some(path) = local_path(&value) {
                        return Some(path);
                    }
                    info!("the dropped file is not on this machine; trying its pixels");
                }
                Err(e) => info!("could not read the dropped file: {e}"),
            }
        }
        if !offered.contains_type(gdk::Texture::static_type()) {
            return None;
        }
        let value = drop
            .read_value_future(gdk::Texture::static_type(), glib::Priority::DEFAULT)
            .await
            .map_err(|e| info!("could not read the dropped pixels: {e}"))
            .ok()?;
        let texture = value.get::<gdk::Texture>().ok()?;
        editor.upgrade()?.picture_file(&texture, "dropped")
    }

    /// Pixels with no file, written out so an image object can hold them: a drag out of a
    /// browser or another editor, or a picture pasted from the desktop's clipboard.
    ///
    /// Into the spool beside the capture, which is the app's own cache and is already what
    /// the janitor sweeps -- `spec/10` §3's "images cross the boundary as files" applies
    /// inside the app too, and an image object holds a path and not a texture.
    pub(super) fn picture_file(&self, texture: &gdk::Texture, how: &str) -> Option<PathBuf> {
        let stem = self.capture.path.file_stem()?.to_string_lossy().into_owned();
        let stamp = glib::real_time();
        let path = self.capture.path.with_file_name(format!("{stem}-{how}-{stamp}.png"));
        Self::encode_png(texture, &path).then_some(path)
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
                            editor.toast("That file is not an image this editor can read", None);
                        }
                        return;
                    }
                }
            };
            let Some(editor) = editor.upgrade() else { return };
            let Some(path) = editor.picture_file(&texture, "pasted") else {
                editor.toast("The pasted picture could not be written out", None);
                return;
            };
            let at =
                editor.canvas.scene().map_or(Point::new(0.0, 0.0), |scene| scene.canvas.center());
            editor.insert_image(&path, Zone::Inside, at);
        });
    }

    /// §4.14's insert: one image object, and the canvas a stitch needed.
    ///
    /// Answers whether anything was inserted, which is what a drop reports back.
    fn insert_image(self: &Rc<Self>, path: &Path, zone: Zone, at: Point) -> bool {
        let Some(mut scene) = self.canvas.scene() else { return false };
        let texture = match gdk::Texture::from_filename(path) {
            Ok(texture) => texture,
            Err(why) => {
                warn!(path = %path.display(), "the image would not load: {why}");
                self.toast("That file is not an image this editor can read", None);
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
            Geometry::Image { bounds: insertion.image, file: path.to_string_lossy().into_owned() },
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
        self.canvas.update_scene(scene);
        self.canvas.center();
        self.canvas.set_selection(vec![id]);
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
    fn a_local_file_is_a_path_and_a_web_address_is_not() {
        let local = gio::File::for_path("/tmp/shot.png");
        assert_eq!(local_path(&local.to_value()), Some(PathBuf::from("/tmp/shot.png")));
        let web = gio::File::for_uri("https://example.com/shot.png");
        assert_eq!(local_path(&web.to_value()), None);
        let list = gdk::FileList::from_array(&[web, local]);
        assert_eq!(local_path(&list.to_value()), None);
    }
}
