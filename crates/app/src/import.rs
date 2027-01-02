// SPDX-License-Identifier: GPL-3.0-or-later

//! Files the user opens with the app, and the clipboard's image (`HIS-04`, `SYS-03`,
//! `spec/07` §3.1's "file" and "clipboard" sources for a pin).
//!
//! Each becomes a capture: copied into the spool under a fresh id with a JSON twin, exactly
//! as the extension writes one, so a card, a pin, the editor and the history treat it as
//! they treat everything else. `CaptureResult::external` is what remembers that it was
//! not a capture -- the history files it as a `File`, and nothing ever moves or trashes
//! the user's original.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use octosnap_core::{CaptureMode, CaptureResult, Rect, SourceWindow};
use octosnap_shell::{BridgeError, ShellBridge};
use tracing::{info, warn};

/// Hands `then` the capture made of a picture file, unless it cannot be opened as one.
/// Any format GDK reads; the spool copy is a PNG -- except a GIF (M5), which is copied as
/// it is: a GIF is its frames, and flattening it to the first one would lose exactly what
/// the GIF editor is for.
///
/// The file is read and written on a worker, since a large photograph is a tenth of a
/// second of decoding and encoding with every card and pin frozen. It is opened here,
/// before this returns, because the caller may remove its name as soon as it is answered:
/// `pin -` does (D175), and an open file stays readable (D216).
pub fn import_file(path: &Path, then: impl FnOnce(CaptureResult) + 'static) {
    let Some(source) = Source::open(path, file_title(path)) else { return };
    let spool = crate::history::History::default_spool();
    in_turn(move || import_named(source, &spool), then);
}

/// What a file is called in the history: its name.
fn file_title(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A picture file, opened to be imported.
struct Source {
    file: File,
    path: PathBuf,
    /// The title its capture takes.
    title: String,
}

impl Source {
    fn open(path: &Path, title: String) -> Option<Self> {
        match File::open(path) {
            Ok(file) => Some(Self { file, path: path.to_path_buf(), title }),
            Err(e) => {
                warn!(path = %path.display(), "cannot open the file as an image: {e}");
                None
            }
        }
    }
}

type Work = Box<dyn FnOnce() -> Option<CaptureResult> + Send>;
type Then = Box<dyn FnOnce(CaptureResult)>;

thread_local! {
    /// The files waiting to be imported, the one asked for first at the front.
    static WAITING: RefCell<VecDeque<(Work, Then)>> = const { RefCell::new(VecDeque::new()) };
    static IMPORTING: Cell<bool> = const { Cell::new(false) };
}

/// Runs `work` on a worker and hands what it made to `then` back here, one file at a time
/// in the order asked: files opened together land as they were named, and a folder of
/// photographs is not decoded all at once.
fn in_turn(
    work: impl FnOnce() -> Option<CaptureResult> + Send + 'static,
    then: impl FnOnce(CaptureResult) + 'static,
) {
    WAITING.with_borrow_mut(|waiting| waiting.push_back((Box::new(work), Box::new(then))));
    if IMPORTING.replace(true) {
        return;
    }
    glib::spawn_future_local(async {
        let _busy = crate::busy::begin();
        while let Some((work, then)) = WAITING.with_borrow_mut(VecDeque::pop_front) {
            if let Ok(Some(capture)) = gio::spawn_blocking(work).await {
                then(capture);
            }
        }
        IMPORTING.set(false);
    });
}

/// [`import_file`]'s work, into `spool`. Blocking.
fn import_named(source: Source, spool: &Path) -> Option<CaptureResult> {
    let Source { mut file, path, title } = source;
    if octosnap_core::history::is_gif(&path) {
        return import_gif(&mut file, &path, &title, spool);
    }
    let mut bytes = Vec::new();
    let texture = file.read_to_end(&mut bytes).map_err(|e| e.to_string()).and_then(|_| {
        gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).map_err(|e| e.to_string())
    });
    let texture = match texture {
        Ok(texture) => texture,
        Err(e) => {
            warn!(path = %path.display(), "cannot open the file as an image: {e}");
            return None;
        }
    };
    import_texture(&texture, &title, spool)
}

/// The clipboard's image as a capture, or `None` when it holds none.
///
/// Pixels, or else a file: OctoSnap copies a GIF as its file (D165), and Files copies any
/// file that way. A GIF stays one ([`import_file`]), so it opens in the GIF editor rather
/// than as its first frame.
///
/// **Read by the shell** (D169). Mutter offers the selection to the focused client only,
/// and this runs from a shortcut, `octosnap open-from-clipboard` or a link, while another
/// application has the keyboard: read through GDK, an app that had never had a focused
/// window got nothing, and one that had kept the types it was offered then, so a file
/// copied after a picture read as nothing. GDK is the reader only when there is no shell
/// to ask, or one from before D169 (its update waits for a logout, D161).
pub async fn import_clipboard<B: ShellBridge>(bridge: Option<&B>) -> Option<CaptureResult> {
    let _busy = crate::busy::begin();
    import_clipboard_into(bridge, &crate::history::History::default_spool()).await
}

async fn import_clipboard_into<B: ShellBridge>(
    bridge: Option<&B>,
    spool: &Path,
) -> Option<CaptureResult> {
    if let Some(bridge) = bridge {
        match through_shell(bridge, spool).await {
            Ok(capture) => return capture,
            Err(e) if gdk_reads_instead(&e) => info!("reading the clipboard through GDK: {e}"),
            Err(e) => {
                warn!("the shell could not read the clipboard: {e}");
                return None;
            }
        }
    }
    through_gdk(spool).await
}

/// Whether GDK reads the clipboard after the shell answered `e`: only when the shell has no
/// such method or is not there. A shell that failed to read it is not second-guessed by a
/// reader that may hold an older selection.
const fn gdk_reads_instead(e: &BridgeError) -> bool {
    e.is_version_mismatch() || e.is_extension_missing()
}

/// The shell's read (`ReadClipboardImage`): a file it wrote beside the spool, imported and
/// then removed, since the spool has its copy and the clipboard's content is not the
/// cache's to keep.
async fn through_shell<B: ShellBridge>(
    bridge: &B,
    spool: &Path,
) -> Result<Option<CaptureResult>, BridgeError> {
    let Some(image) = bridge.read_clipboard_image().await? else {
        info!("the clipboard holds no image");
        return Ok(None);
    };
    let title = image.name.clone().unwrap_or_else(|| "Clipboard".to_owned());
    let capture = import_on_a_worker(&image.path, title, spool).await;
    if let Err(e) = std::fs::remove_file(&image.path) {
        warn!(path = %image.path.display(), "could not remove the clipboard's read: {e}");
    }
    Ok(capture)
}

/// GDK's read, which sees the selection only while one of the app's windows has the
/// keyboard.
async fn through_gdk(spool: &Path) -> Option<CaptureResult> {
    let clipboard = gdk::Display::default()?.clipboard();
    // Another application offers MIME types, not GTypes; the union says which of them GTK
    // can read as what.
    let readable = clipboard.formats().union_deserialize_types();
    if readable.contains_type(gdk::Texture::static_type()) {
        match clipboard.read_texture_future().await {
            Ok(Some(texture)) => {
                let spool = spool.to_path_buf();
                let import = move || import_texture(&texture, "Clipboard", &spool);
                return gio::spawn_blocking(import).await.ok().flatten();
            }
            Ok(None) => {}
            Err(e) => warn!("could not read an image from the clipboard: {e}"),
        }
    }
    if let Some(path) = clipboard_file(&clipboard).await {
        return import_on_a_worker(&path, file_title(&path), spool).await;
    }
    info!("the clipboard holds no image");
    None
}

/// The file at `path` imported into `spool` on a worker.
async fn import_on_a_worker(path: &Path, title: String, spool: &Path) -> Option<CaptureResult> {
    let source = Source::open(path, title)?;
    let spool = spool.to_path_buf();
    gio::spawn_blocking(move || import_named(source, &spool)).await.ok().flatten()
}

/// The first file on the clipboard, when it holds a list of them: a GIF OctoSnap copied
/// (D165), or whatever was copied in Files.
pub async fn clipboard_file(clipboard: &gdk::Clipboard) -> Option<std::path::PathBuf> {
    if !clipboard.formats().union_deserialize_types().contains_type(gdk::FileList::static_type()) {
        return None;
    }
    match clipboard.read_value_future(gdk::FileList::static_type(), glib::Priority::DEFAULT).await {
        Ok(value) => value.get::<gdk::FileList>().ok()?.files().into_iter().next()?.path(),
        Err(e) => {
            warn!("could not read a file from the clipboard: {e}");
            None
        }
    }
}

/// A GIF file as a capture: the bytes copied into the spool under a fresh id, its size and
/// length read from its frames. `mode: Record`, so the flow names a save `.gif` and the
/// card is a GIF card -- the badge, Trim, no Pin; `external` still says where it came from,
/// and the history files it as a `File` like any opened picture.
fn import_gif(file: &mut File, path: &Path, title: &str, spool: &Path) -> Option<CaptureResult> {
    if let Err(e) = std::fs::create_dir_all(spool) {
        warn!(spool = %spool.display(), "could not create the spool: {e}");
        return None;
    }
    let id = octosnap_core::capture::fresh_id();
    let target = spool.join(format!("{id}.gif"));
    // Its permissions go with it, as a copy by name would take them.
    let copied = File::create(&target).and_then(|mut out| {
        std::io::copy(file, &mut out)?;
        out.set_permissions(file.metadata()?.permissions())
    });
    if let Err(e) = copied {
        warn!(path = %path.display(), "could not copy the GIF into the spool: {e}");
        let _ = std::fs::remove_file(&target);
        return None;
    }
    let timeline = match octosnap_media::gif_edit::scan(&target) {
        Ok(timeline) if !timeline.is_empty() => Some(timeline),
        Ok(_) => {
            warn!(path = %path.display(), "the GIF has no frames");
            None
        }
        Err(e) => {
            warn!(path = %path.display(), "cannot open the file as a GIF: {e}");
            None
        }
    };
    let Some(timeline) = timeline else {
        let _ = std::fs::remove_file(&target);
        return None;
    };
    let capture = CaptureResult {
        meta_path: target.with_extension("json"),
        path: target,
        mode: CaptureMode::Record,
        rect: Rect::new(
            0,
            0,
            i32::try_from(timeline.width).unwrap_or(i32::MAX),
            i32::try_from(timeline.height).unwrap_or(i32::MAX),
        ),
        scale: 1.0,
        display: String::new(),
        cursor_rect: None,
        source_window: SourceWindow {
            app_id: String::new(),
            app_name: String::new(),
            title: title.to_owned(),
        },
        window_alpha: false,
        timestamp: glib::real_time().unsigned_abs(),
        confirmed_at: None,
        animation_ms: 0,
        requested_action: None,
        modifiers: 0,
        external: true,
        linebreaks: None,
        project: None,
        duration_ms: Some(timeline.duration_ms()),
    };
    write_twin(&capture);
    info!(
        path = %capture.path.display(),
        width = timeline.width,
        height = timeline.height,
        frames = timeline.len(),
        title,
        "imported a GIF into the spool"
    );
    Some(capture)
}

fn import_texture(texture: &gdk::Texture, title: &str, spool: &Path) -> Option<CaptureResult> {
    if let Err(e) = std::fs::create_dir_all(spool) {
        warn!(spool = %spool.display(), "could not create the spool: {e}");
        return None;
    }
    let id = octosnap_core::capture::fresh_id();
    let path = spool.join(format!("{id}.png"));
    if !crate::editor::Editor::encode_png(texture, &path) {
        return None;
    }
    // Logical is physical for a file: it was never on a screen, so its pixels are its size.
    let capture = CaptureResult {
        meta_path: path.with_extension("json"),
        path,
        mode: CaptureMode::Area,
        rect: Rect::new(0, 0, texture.width(), texture.height()),
        scale: 1.0,
        display: String::new(),
        cursor_rect: None,
        source_window: SourceWindow {
            app_id: String::new(),
            app_name: String::new(),
            title: title.to_owned(),
        },
        window_alpha: false,
        timestamp: glib::real_time().unsigned_abs(),
        confirmed_at: None,
        animation_ms: 0,
        requested_action: None,
        modifiers: 0,
        external: true,
        linebreaks: None,
        project: None,
        duration_ms: None,
    };
    write_twin(&capture);
    info!(
        path = %capture.path.display(),
        width = texture.width(),
        height = texture.height(),
        title,
        "imported into the spool"
    );
    Some(capture)
}

/// The JSON twin beside a spool file, as the extension writes one: whole, or not at all. Why
/// one was not written is in the log.
pub(crate) fn write_twin(capture: &CaptureResult) -> bool {
    crate::history::write_json(&capture.meta_path, capture)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use octosnap_shell::{ClipboardImage, NullBridge};

    use super::*;

    /// A fresh context per test, as `flow.rs`'s tests take one: the default context is one
    /// thread's at a time, and cargo runs these in parallel.
    fn run<F: std::future::Future>(future: F) -> F::Output {
        glib::MainContext::new().block_on(future)
    }

    /// Three frames, 48x32, looping: `clipboard-test.sh`'s GIF.
    const GIF: &str = "R0lGODlhMAAgAIEAANwoKP///wAAAAAAACH/C05FVFNDQVBFMi4wAwEAAAAh+QQAHgAAACwAAAAAMAAgAAAIZwABCBxIsKDBgwgTKlzIsKHDhxAjSpxIsaLFixgzatyoMIDHjyADcEwYsuRIhCVDnjyYEuRKgy0/viwY0+NMgjVF3hSYcyfPmj4B9PQ5dGfRm0dnJn25dGXTk0+DSp1KtarVq1iDBgQAIfkEAR4AAgAsAAAAADAAIACBKLQ8////AAAAAAAACGcAAQgcSLCgwYMIEypcyLChw4cQI0qcSLGixYsYM2rciDGAx48gA3BMGLLkSIQlQ548mBLkSoMtP74sGNPjTII1Rd4UmHMnz5o+AfT0OXRn0ZtHZyZ9uXRl05NPg0qdSrWq1atYLwYEACH5BAEeAAIALAAAAAAwACAAgShQ3P///wAAAAAAAAhnAAEIHEiwoMGDCBMqXMiwocOHECNKnEixosWLGDNq3MhRYYCPIEMG6IhQpEmSB02KRGlQZUiWBV2ChElQ5keaA22OxAlAJ8+eNn/65DkUZ1GaR2EmZbkUZVOST39KnUq1qtWrWBMGBAA7";

    /// D169: a GIF file the shell read off the clipboard -- one OctoSnap copied (D165), or
    /// one copied in Files -- comes in as a GIF, under the file's own name, and the shell's
    /// copy goes once the spool has its own.
    ///
    /// GDK is never reached here: no test initialises it, and its first call would panic.
    #[test]
    fn a_gif_the_shell_read_is_imported_under_its_name_and_the_read_removed() {
        let temp = tempfile::tempdir().expect("temp dir");
        let spool = temp.path().join("spool");
        let read = temp.path().join("clipboard-read").join("01M4D4XD98A5CG004H15FTMR0G.gif");
        std::fs::create_dir_all(read.parent().expect("parent")).expect("read dir");
        std::fs::write(&read, glib::base64_decode(GIF)).expect("write the read");
        let bridge = NullBridge::default();
        bridge.set_clipboard_image(Some(ClipboardImage {
            path: read.clone(),
            name: Some("Shot 1.gif".to_owned()),
        }));

        let capture = run(import_clipboard_into(Some(&bridge), &spool)).expect("a capture");

        assert_eq!(bridge.clipboard_reads(), 1);
        assert_eq!(capture.mode, CaptureMode::Record, "a GIF stays a GIF");
        assert_eq!((capture.rect.width, capture.rect.height), (48, 32));
        assert_eq!(capture.source_window.title, "Shot 1.gif");
        assert!(capture.external);
        assert!(
            capture.path.starts_with(&spool) && capture.path.exists(),
            "{}",
            capture.path.display()
        );
        assert_eq!(std::fs::read(&capture.path).expect("spool copy"), glib::base64_decode(GIF));
        assert!(!read.exists(), "the shell's read is removed once the spool has its copy");
    }

    /// Files land in the order they were asked for, however long each takes, and one that
    /// is not a picture does not hold up the next.
    #[test]
    fn imports_finish_in_the_order_asked() {
        let context = glib::MainContext::new();
        let order = std::rc::Rc::new(RefCell::new(Vec::new()));
        let temp = tempfile::tempdir().expect("temp dir");
        let spool = temp.path().join("spool");
        context
            .with_thread_default(|| {
                for (name, ms) in [("slow", 60), ("broken", 0), ("quick", 0)] {
                    let order = std::rc::Rc::clone(&order);
                    let gif = temp.path().join(format!("{name}.gif"));
                    let bytes = if name == "broken" {
                        b"GIF89a".to_vec()
                    } else {
                        glib::base64_decode(GIF)
                    };
                    std::fs::write(&gif, bytes).expect("write");
                    let source = Source::open(&gif, name.to_owned()).expect("open");
                    // The name may go as soon as the file is open, as `pin -`'s does.
                    std::fs::remove_file(&gif).expect("remove");
                    let spool = spool.clone();
                    let work = move || {
                        std::thread::sleep(std::time::Duration::from_millis(ms));
                        import_named(source, &spool)
                    };
                    in_turn(work, move |capture| {
                        order.borrow_mut().push(capture.source_window.title);
                    });
                }
                while IMPORTING.get() {
                    context.iteration(true);
                }
            })
            .expect("this thread's context");
        assert_eq!(*order.borrow(), ["slow", "quick"]);
        let spooled = std::fs::read_dir(&spool).expect("spool").count();
        assert_eq!(spooled, 4, "two GIFs and their twins, nothing of the broken one");
    }

    /// The shell said the clipboard holds no image: that is the answer, and GDK, which may
    /// hold an older selection, is not asked instead.
    #[test]
    fn no_image_from_the_shell_is_no_image() {
        let temp = tempfile::tempdir().expect("temp dir");
        let bridge = NullBridge::default();

        assert!(run(import_clipboard_into(Some(&bridge), temp.path())).is_none());
        assert_eq!(bridge.clipboard_reads(), 1);
    }

    /// GDK reads instead only for a shell without the method -- the extension from before
    /// D169 that runs until the logout after an update (D161) -- or no shell at all.
    #[test]
    fn gdk_reads_only_when_the_shell_cannot_be_asked() {
        assert!(gdk_reads_instead(&BridgeError::Unsupported { method: "ReadClipboardImage" }));
        assert!(gdk_reads_instead(&BridgeError::Unavailable("not enabled".to_owned())));
        assert!(!gdk_reads_instead(&BridgeError::MalformedReply {
            method: "ReadClipboardImage",
            detail: "not (ss)".to_owned(),
        }));
        let refused =
            glib::Error::new(gio::DBusError::Failed, "the clipboard is the app's to read");
        assert!(!gdk_reads_instead(&BridgeError::Dbus(refused)));
    }
}
