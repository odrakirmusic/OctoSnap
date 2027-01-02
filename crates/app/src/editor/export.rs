// SPDX-License-Identifier: GPL-3.0-or-later

//! The document as `<capture>-annotated.png`: rendered and read back on the main loop,
//! encoded off it where the caller can wait, and not made twice.
//!
//! Two things were paid for again and again. The encode, on the main loop, for every Copy
//! and Save: about 100 ms of a 5K export (D54). And the whole export for a second output of
//! a document that had not changed, which a Close right after a Copy always was.
//!
//! **One encode at a time in an editor, and its every other export waits for it.** Every
//! export of one capture is the same file, so two writes under way at once would leave
//! whichever ended last, not whichever was asked for last. [`Editor::settle_export`]
//! finishes the one under way, waiting for its worker if it must, before anything else
//! renders, reuses or closes. The wait is never longer than the encode was when it ran on
//! the main loop.
//!
//! Two editors open on one capture share that name and not that rule. So each write has a
//! partial file of its own, and remembers the file it wrote by what it read off that
//! partial: the name always holds one whole picture, and an editor knows whether it is its
//! own.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::SystemTime;

use adw::prelude::*;
use gtk::glib;
use octosnap_scene::Scene;
use tracing::{debug, info, warn};

use super::window::Editor;

/// A rendered texture read back: what an encoder needs, which may go to any thread.
#[derive(Debug)]
pub(crate) struct Downloaded {
    bytes: glib::Bytes,
    stride: usize,
    width: u32,
    height: u32,
}

impl Downloaded {
    /// Downloaded as `R8g8b8a8`, which is **straight** RGBA rather than Cairo's
    /// premultiplied ARGB32 -- the same reason `Canvas::sample` asks for that format. PNG
    /// stores straight alpha, so premultiplied bytes would darken every semi-transparent
    /// pixel: a 55 % highlighter stroke and a filled rectangle with opacity are exactly
    /// the objects that would come out wrong, and only against a light background.
    pub(crate) fn of(texture: &gtk::gdk::Texture) -> Option<Self> {
        let (width, height) = (texture.width(), texture.height());
        let (Ok(wide), Ok(high)) = (u32::try_from(width), u32::try_from(height)) else {
            warn!(width, height, "a texture with no size cannot be encoded");
            return None;
        };
        let mut downloader = gtk::gdk::TextureDownloader::new(texture);
        downloader.set_format(gtk::gdk::MemoryFormat::R8g8b8a8);
        let (bytes, stride) = downloader.download_bytes();
        Some(Self { bytes, stride, width: wide, height: high })
    }

    /// Writes the pixels as a PNG, whole or not at all, and answers with the file this
    /// call wrote.
    ///
    /// Into a file of its own beside `path`, which then takes its name. A reader of the
    /// last export -- the shell reading it for the clipboard, a save copying it -- runs
    /// beside an encode on a worker, and must find a whole file. The partial's name is a
    /// PNG's with no twin, so one left by a crash is cleared by the spool janitor.
    ///
    /// The answer is read from the partial before it takes the name: afterwards another
    /// writer's file may be there already, and renaming changes nothing it is told by.
    pub(crate) fn write(&self, path: &Path) -> Option<Stamp> {
        let partial = partial_beside(path);
        let written = self.write_to(&partial).and_then(|stamp| {
            std::fs::rename(&partial, path)?;
            Ok(stamp)
        });
        written
            .inspect_err(|e| {
                warn!(path = %path.display(), "could not write the export: {e}");
                let _ = std::fs::remove_file(&partial);
            })
            .ok()
    }

    /// The pixels as a PNG in memory, or `None` if they cannot be encoded.
    pub(crate) fn png(&self) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        self.encode(&mut bytes)
            .inspect_err(|e| warn!("could not encode a picture: {e}"))
            .ok()
            .map(|()| bytes)
    }

    /// The pixels as a texture of their own, sharing the bytes: what reading the file
    /// [`Self::write`] makes would give, without reading it.
    pub(crate) fn texture(&self) -> Option<gtk::gdk::Texture> {
        let (Ok(width), Ok(height)) = (i32::try_from(self.width), i32::try_from(self.height))
        else {
            return None;
        };
        let format = gtk::gdk::MemoryFormat::R8g8b8a8;
        Some(gtk::gdk::MemoryTexture::new(width, height, format, &self.bytes, self.stride).upcast())
    }

    fn write_to(&self, path: &Path) -> Result<Stamp, png::EncodingError> {
        let mut file = std::fs::File::create(path)?;
        self.encode(&mut file)?;
        Ok(Stamp::of(&file.metadata()?))
    }

    /// The pixels as a PNG, compressed as suits the picture, with every error there is to
    /// have asked for ([`octosnap_stitch::write_png`]).
    fn encode(&self, out: impl Write) -> Result<(), png::EncodingError> {
        octosnap_stitch::write_png(out, self.width, self.height, self.stride, &self.bytes)
    }
}

/// A name of its own for one write of `path`: two writes of one name may be under way.
fn partial_beside(path: &Path) -> PathBuf {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let write = WRITES.fetch_add(1, Ordering::Relaxed);
    path.with_extension(format!("writing-{}-{write}.png", std::process::id()))
}

/// What tells a file apart from one written over it since.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    inode: u64,
    len: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    fn of(found: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self { inode: found.ino(), len: found.len(), modified: found.modified().ok() }
    }

    /// The stamp of whatever has the name now.
    fn at(path: &Path) -> Option<Self> {
        std::fs::metadata(path).ok().map(|found| Self::of(&found))
    }
}

/// The export on disk: which document it is a picture of, and the file as it was written.
#[derive(Debug)]
struct Written {
    scene: Scene,
    scale: f64,
    path: PathBuf,
    stamp: Stamp,
}

/// What an export does once its file is there, or once it cannot be.
type Then = Box<dyn FnOnce(&Editor, Option<PathBuf>)>;

/// An encode under way on a worker.
struct Encoding {
    id: u64,
    scene: Scene,
    scale: f64,
    path: PathBuf,
    /// The file the worker wrote, or `None` if it could not.
    done: mpsc::Receiver<Option<Stamp>>,
    then: Then,
}

thread_local! {
    /// Where the encodes run, and nothing else. Not GIO's pool, which the thumbnails, the
    /// wallpapers, OCR and the redactions share and which runs a limited number of jobs at
    /// once: the main loop waits for an encode in `settle_export`, and would have waited
    /// for every job queued ahead of it as well. This one has no limit, so a job starts
    /// when it is pushed. Kept for the run, because dropping a pool waits for its jobs.
    static ENCODERS: Option<glib::ThreadPool> = glib::ThreadPool::shared(None)
        .inspect_err(|e| warn!("no threads to encode exports on: {e}"))
        .ok();
}

/// Starts `work` on [`ENCODERS`]. The first half of the answer is where its result comes,
/// for a main loop that has to wait for it, and the second ends when the work has. A job
/// that could not be started, or that panicked, leaves the first empty.
pub(super) fn on_worker<T: Send + 'static, W: FnOnce() -> T + Send + 'static>(
    work: W,
) -> (mpsc::Receiver<T>, impl Future<Output = ()> + use<T, W>) {
    let (send, answer) = mpsc::sync_channel(1);
    // Nobody to tell only when the editor went without finishing this.
    let job = move || {
        let _ = send.send(work());
    };
    // A job that could not be started is dropped with its end of the channel.
    let worker = ENCODERS.with(|pool| pool.as_ref().and_then(|p| p.push_future(job).ok()));
    let ended = async move {
        if let Some(worker) = worker {
            let _ = worker.await;
        }
    };
    (answer, ended)
}

/// The editor's export file, and the encode under way for it.
#[derive(Default)]
pub(super) struct Exports {
    last: RefCell<Option<Written>>,
    encoding: RefCell<Option<Encoding>>,
    started: Cell<u64>,
}

impl std::fmt::Debug for Exports {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Exports")
            .field("encoding", &self.encoding.borrow().is_some())
            .finish_non_exhaustive()
    }
}

impl Exports {
    /// Remembers that the file written for `path`, told by `stamp`, holds `scene` at
    /// `scale`.
    fn remember(&self, scene: Scene, scale: f64, path: &Path, stamp: Stamp) {
        *self.last.borrow_mut() = Some(Written { scene, scale, path: path.to_path_buf(), stamp });
    }

    /// The file that already holds `scene` at `scale`, if nothing has been written over
    /// it since: another editor on the same capture exports to the same name.
    pub(super) fn holding(&self, scene: &Scene, scale: f64) -> Option<PathBuf> {
        let last = self.last.borrow();
        let written = last.as_ref()?;
        let same = written.scale.to_bits() == scale.to_bits()
            && written.scene == *scene
            && Stamp::at(&written.path) == Some(written.stamp);
        same.then(|| written.path.clone())
    }
}

impl Editor {
    /// Where [`Self::export_png`] writes: `<stem>-annotated.png` beside the capture.
    pub(super) fn export_path(&self) -> Option<PathBuf> {
        let stem = self.capture.path.file_stem()?.to_string_lossy().into_owned();
        Some(self.capture.path.with_file_name(format!("{stem}-annotated.png")))
    }

    /// Renders the document and writes it beside the capture in the spool, before
    /// returning: for what has to have the file now, a drag or a pin.
    ///
    /// Beside the capture rather than in `/tmp`: the spool is the app's own cache, the
    /// file has to outlive a drag that the user may take their time over, and
    /// `spec/04` §7's history looks for captures there. One file per annotated capture,
    /// overwritten on each export, so annotating for ten minutes leaves one.
    pub(super) fn export_png(&self, scale: f64) -> Option<PathBuf> {
        self.settle(super::pending::Work::Picture);
        self.settle_export();
        let started = std::time::Instant::now();
        let scene = self.canvas.scene()?;
        if let Some(path) = self.exports.holding(&scene, scale) {
            debug!(path = %path.display(), "the export on disk is this document");
            return Some(path);
        }
        let texture = self.canvas.render_texture(scale)?;
        let path = self.export_path()?;
        let stamp = Downloaded::of(&texture)?.write(&path)?;
        info!(
            path = %path.display(),
            width = texture.width(),
            height = texture.height(),
            scale,
            total_ms = format!("{:.1}", started.elapsed().as_secs_f64() * 1000.0),
            "exported"
        );
        self.exports.remember(scene, scale, &path, stamp);
        Some(path)
    }

    /// [`Self::export_png`] for what can be told later: the render and its read-back
    /// happen now, so `then` gets the document as it is at this call whatever is drawn
    /// next, and the encode happens on a worker. `then` runs at once when there is nothing
    /// to encode.
    pub(super) fn export_then(
        self: &Rc<Self>,
        scale: f64,
        then: impl FnOnce(&Editor, Option<PathBuf>) + 'static,
    ) {
        self.settle_export();
        let started = std::time::Instant::now();
        let Some(scene) = self.canvas.scene() else {
            then(self, None);
            return;
        };
        if let Some(path) = self.exports.holding(&scene, scale) {
            debug!(path = %path.display(), "the export on disk is this document");
            then(self, Some(path));
            return;
        }
        let pixels = self.canvas.render_texture(scale).as_ref().and_then(Downloaded::of);
        let (Some(pixels), Some(path)) = (pixels, self.export_path()) else {
            then(self, None);
            return;
        };
        let (width, height) = (pixels.width, pixels.height);
        let main_ms = started.elapsed().as_secs_f64() * 1000.0;
        let to = path.clone();
        let job = move || {
            let written = pixels.write(&to);
            if written.is_some() {
                info!(
                    path = %to.display(),
                    width,
                    height,
                    scale,
                    main_ms = format!("{main_ms:.1}"),
                    total_ms = format!("{:.1}", started.elapsed().as_secs_f64() * 1000.0),
                    "exported"
                );
            }
            written
        };
        let (done, ended) = on_worker(job);
        let id = self.exports.started.get().wrapping_add(1);
        self.exports.started.set(id);
        *self.exports.encoding.borrow_mut() =
            Some(Encoding { id, scene, scale, path, done, then: Box::new(then) });
        // Holds the editor until the file is written, so what was asked for is done
        // however the window goes meanwhile.
        let editor = Rc::clone(self);
        glib::spawn_future_local(async move {
            ended.await;
            if editor.exports.encoding.borrow().as_ref().is_some_and(|e| e.id == id) {
                editor.settle_export();
            }
        });
    }

    /// Finishes the export being encoded, if there is one, waiting for its worker.
    pub(super) fn settle_export(&self) {
        // Out of the cell first: `then` may well export again.
        let encoding = self.exports.encoding.borrow_mut().take();
        let Some(Encoding { scene, scale, path, done, then, .. }) = encoding else { return };
        let written = done.recv().ok().flatten();
        if let Some(stamp) = written {
            self.exports.remember(scene, scale, &path, stamp);
        }
        then(self, written.map(|_| path));
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use octosnap_scene::{Base, Bounds};

    fn pixels(width: u32, height: u32, stride: usize, value: u8) -> Downloaded {
        let bytes = glib::Bytes::from_owned(vec![value; stride * height as usize]);
        Downloaded { bytes, stride, width, height }
    }

    /// Pixels that do not compress, so that the file is long and writing it takes a while.
    fn noise(side: u32, seed: u8) -> Downloaded {
        let mut state = u32::from(seed) + 1;
        let bytes: Vec<u8> = (0..side * side * 4)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                state.to_le_bytes()[3]
            })
            .collect();
        let bytes = glib::Bytes::from_owned(bytes);
        Downloaded { bytes, stride: side as usize * 4, width: side, height: side }
    }

    fn decoded(path: &Path) -> Vec<u8> {
        let decoder =
            png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut image = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut image).unwrap();
        // The end of the file as well as its pixels.
        reader.finish().unwrap();
        image
    }

    #[test]
    fn a_padded_download_is_written_whole_and_leaves_no_partial() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot-annotated.png");
        std::fs::write(&path, b"the last export").unwrap();
        assert_eq!(pixels(3, 2, 16, 7).write(&path), Stamp::at(&path));
        assert_eq!(decoded(&path), vec![7; 24], "the rows without their padding");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_write_that_fails_leaves_the_last_export() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot-annotated.png");
        std::fs::write(&path, b"the last export").unwrap();
        let mut short = pixels(3, 2, 12, 7);
        short.height = 3;
        assert_eq!(short.write(&path), None);
        assert_eq!(std::fs::read(&path).unwrap(), b"the last export");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// A disk with `room` bytes left on it.
    struct Disk {
        room: usize,
    }

    impl Write for Disk {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.room == 0 {
                return Err(std::io::Error::other("no space left"));
            }
            let taken = bytes.len().min(self.room);
            self.room -= taken;
            Ok(taken)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_disk_that_fills_anywhere_in_the_file_is_a_failed_write() {
        let image = noise(64, 7);
        let mut whole = Vec::new();
        image.encode(&mut whole).unwrap();
        let len = whole.len();
        // The last few dozen bytes are the ones nothing but the finish writes.
        for room in (0..len).step_by(251).chain(len - 64..len) {
            assert!(image.encode(Disk { room }).is_err(), "room for {room} of {len} bytes");
        }
        assert!(image.encode(Disk { room: len }).is_ok());
    }

    #[test]
    fn two_writes_of_one_name_at_once_are_both_whole_and_know_which_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot-annotated.png");
        let images = [noise(256, 3), noise(256, 9)];
        for _ in 0..20 {
            let together = std::sync::Barrier::new(images.len());
            let stamps: Vec<_> = std::thread::scope(|scope| {
                let writes = images.each_ref().map(|image| {
                    let (path, together) = (&path, &together);
                    scope.spawn(move || {
                        together.wait();
                        image.write(path)
                    })
                });
                writes.into_iter().map(|write| write.join().unwrap()).collect()
            });
            let there = decoded(&path);
            let winner = images.iter().position(|image| there == image.bytes[..]).unwrap();
            assert!(stamps.iter().all(Option::is_some), "both writes succeed: {stamps:?}");
            assert_eq!(stamps[winner], Stamp::at(&path));
            assert_ne!(stamps[1 - winner], Stamp::at(&path));
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn the_file_on_disk_is_reused_for_its_own_document_and_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot-annotated.png");
        let exports = Exports::default();
        let scene = Scene::new(Base::new("shot.png", 3.0, 2.0, 1.0));
        assert_eq!(exports.holding(&scene, 1.0), None, "nothing written yet");
        let stamp = pixels(3, 2, 12, 7).write(&path).unwrap();
        exports.remember(scene.clone(), 1.0, &path, stamp);
        assert_eq!(exports.holding(&scene, 1.0), Some(path.clone()));
        assert_eq!(exports.holding(&scene, 0.5), None, "another scale");

        let mut cropped = scene.clone();
        cropped.canvas = Bounds::new(0.0, 0.0, 2.0, 2.0);
        assert_eq!(exports.holding(&cropped, 1.0), None, "another document");

        // Written over, by another editor on the same capture, to the same length.
        assert!(pixels(3, 2, 12, 9).write(&path).is_some());
        assert_eq!(exports.holding(&scene, 1.0), None, "another file under the name");
        // And remembered by what was written, not by what has the name when it is told.
        exports.remember(scene.clone(), 1.0, &path, stamp);
        assert_eq!(exports.holding(&scene, 1.0), None, "another's file is never this one");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(exports.holding(&scene, 1.0), None, "no file");
    }
}
