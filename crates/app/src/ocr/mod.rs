// SPDX-License-Identifier: GPL-3.0-or-later

//! `spec/07` §2's text recognition, in the application.
//!
//! > Select an area -> sound -> recognized text is copied -> notification "Text copied"
//! > with the first line as preview and a **Show** action opening a small window with the
//! > text (editable, Copy, Search).
//!
//! `crates/ocr` decides what a capture *says*; this decides what happens next, and does
//! it. The engine is held between reads rather than opened for each, because a person who
//! reads one region reads another, and let go once nobody has for half a minute
//! ([`KEPT_FOR_S`], D212).

pub mod download;
pub mod pill;
pub mod prefs;
pub mod reading;
pub mod window;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use octosnap_ocr::{Breaks, Engine, Gray, Pace, Read, Reader, Script, Word, packs, rapid::Rapid};
use octosnap_stitch::Frame;
use tracing::{debug, info, warn};

/// The one engine, or nothing yet.
fn slot() -> &'static Mutex<Option<Arc<dyn Engine>>> {
    static ENGINE: OnceLock<Mutex<Option<Arc<dyn Engine>>>> = OnceLock::new();
    ENGINE.get_or_init(|| Mutex::new(None))
}

/// The engine, opened on first use and kept for [`KEPT_FOR_S`] after the last read.
///
/// **Only ever called from a worker thread.** Opening it is loading a 4.8 MB detection
/// model, which is 15 ms or so and the recogniser 20 more when it is first asked for. That
/// was a tenth to a fifth of a second until D212, on the main loop until D97, and a few
/// frames of it are still not the main loop's to spend. [`read`], [`words`] and
/// [`get_ready`] are the callers, each from inside its `spawn_blocking`.
///
/// Behind a lock rather than a `OnceLock`, because it is let go when idle, and because the
/// first pack a user installs brings the first detection model on the machine with it
/// ([`reopen`]).
///
/// A failure is **not** kept: it is a model that is missing or damaged, which a download
/// fixes, and a cached refusal would outlive the fix.
///
/// # Errors
/// The message to show the user, already phrased for them.
fn engine() -> Result<Arc<dyn Engine>, String> {
    let mut held = slot().lock().map_err(|_| {
        // Poisoned: something panicked while the engine was being swapped.
        warn!("the text-recognition engine is unavailable after a panic");
        "the reader stopped unexpectedly".to_owned()
    })?;
    if let Some(engine) = held.as_ref() {
        return Ok(Arc::clone(engine));
    }
    let home = home();
    let at = std::time::Instant::now();
    let rapid = Rapid::open(&home).map_err(|why| {
        warn!(home = %home.display(), "no text-recognition engine: {why}");
        format!("{why}")
    })?;
    let ms = at.elapsed().as_millis();
    info!(home = %home.display(), ms, "opened the text-recognition engine");
    let engine: Arc<dyn Engine> = Arc::new(rapid);
    Ok(Arc::clone(held.insert(engine)))
}

/// Which packs there are, as a number that is another one after every change to them.
static PACKS_VERSION: AtomicU64 = AtomicU64::new(0);

/// [`PACKS_VERSION`], to keep with words that were read: with another pack, the same
/// picture can say something else.
pub fn packs_version() -> u64 {
    PACKS_VERSION.load(Ordering::Relaxed)
}

/// Throws the engine away, so the next read opens a fresh one.
///
/// Called after a pack is installed or removed. Opening the detection model happens on the
/// next read, which is already on a worker thread.
pub fn reopen() {
    PACKS_VERSION.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut held) = slot().lock() {
        *held = None;
        info!("the text-recognition engine will be opened again on the next read");
    }
    crate::history::reader::packs_changed();
}

/// How long the engine is kept after a read, in seconds.
///
/// Long enough for the next region of the same page, and for the history's reader, which
/// takes a capture every five. After it, what the engine holds is better given back: some
/// twenty megabytes of models and buffers and nine threads, in a service that runs until the
/// session ends and may not read again today. Opening it again takes 40 ms, and most reads
/// do not wait for it: see [`get_ready`] (D212).
const KEPT_FOR_S: u32 = 30;

thread_local! {
    /// How many reads are under way, and the timer that lets the engine go, which only runs
    /// while there are none.
    static UNDER_WAY: Cell<usize> = const { Cell::new(0) };
    static LETTING_GO: RefCell<Option<glib::SourceId>> = const { RefCell::new(None) };
}

/// One read under way, for as long as it is held: the engine stays. When the last one is
/// dropped, a single timer starts, and if no other read begins before it ends the engine is
/// let go. There is no timer while a read runs, nor once the engine is gone.
struct UnderWay;

impl UnderWay {
    fn begin() -> Self {
        UNDER_WAY.set(UNDER_WAY.get() + 1);
        if let Some(timer) = LETTING_GO.take() {
            timer.remove();
        }
        Self
    }
}

impl Drop for UnderWay {
    fn drop(&mut self) {
        let left = UNDER_WAY.get().saturating_sub(1);
        UNDER_WAY.set(left);
        if left > 0 || !crate::give_back::has_an_app() {
            return;
        }
        let timer = glib::timeout_add_seconds_local_once(KEPT_FOR_S, || {
            LETTING_GO.take();
            // On a worker: the lock can be held by an engine being opened.
            drop(gio::spawn_blocking(let_go));
            // What the engine held is free with it.
            crate::give_back::later();
        });
        if let Some(before) = LETTING_GO.replace(Some(timer)) {
            before.remove();
        }
        // What the read itself took is free now, the history reader's among them.
        crate::give_back::later();
    }
}

/// Whether anything is being read.
pub fn is_reading() -> bool {
    UNDER_WAY.get() > 0
}

/// Lets the engine go, with its models and its threads. A read still using it, one whose
/// asker has gone, holds its own handle and finishes.
fn let_go() {
    let held = slot().lock().ok().and_then(|mut held| held.take());
    if held.is_some() {
        drop(held);
        // Read by `textpack-test.sh`.
        info!("the text-recognition engine was let go, after {KEPT_FOR_S} s without a read");
    }
}

/// Where the model packs live. `spec/10` §4 names it: `~/.local/share/octosnap/ocr/`.
#[must_use]
pub fn home() -> PathBuf {
    glib::user_data_dir().join("octosnap").join("ocr")
}

/// Whether anything can be read at all, which is what the settings page and the
/// post-capture path both need to know before they promise the user anything.
///
/// Asked of the disk, not of the engine (D97). It used to open the engine to find out,
/// which was a tenth of a second of frozen main loop to answer a question about files.
///
/// The detection model counts, because every pack needs it and only one is ever
/// downloaded: a home with `latin/` and no `detect/` is an interrupted download, and D85's
/// "no language pack is installed" is the right thing to say about it.
#[must_use]
pub fn ready() -> bool {
    ready_in(&home())
}

/// [`ready`] against a named directory, so the rule can be tested without a home.
fn ready_in(home: &Path) -> bool {
    packs::detector(home) && packs::all().iter().any(|pack| packs::installed(home, pack.script))
}

/// The pack Settings points at when a read found none (D171).
///
/// The script `ocr-language` names, when it names one: the user has said what they read.
/// Otherwise the one the user's own language is written in, from the first of `languages`
/// (`g_get_language_names`, most preferred first) that names a language, and Latin when
/// none does, because Latin is the script of the most languages and of every URL.
#[must_use]
pub fn suggested<S: AsRef<str>>(configured: Option<Script>, languages: &[S]) -> Script {
    if let Some(script) = configured {
        return script;
    }
    let language = languages
        .iter()
        .map(|name| {
            // `de_CH.UTF-8@euro` -> `de`.
            let name = name.as_ref();
            name.split(['_', '.', '@']).next().unwrap_or(name)
        })
        .find(|code| !code.is_empty() && *code != "C" && *code != "POSIX");
    match language {
        Some("zh" | "ja") => Script::Cjk,
        Some("ko") => Script::Korean,
        Some("ru" | "uk" | "be" | "bg" | "sr" | "mk" | "kk" | "ky" | "mn" | "tg" | "tt") => {
            Script::Cyrillic
        }
        Some("ar" | "fa" | "ur" | "ps" | "ug" | "ckb") => Script::Arabic,
        Some("hi" | "mr" | "ne" | "sa" | "mai" | "bho") => Script::Devanagari,
        _ => Script::Latin,
    }
}

/// A pack has just been installed: the read that waited for one is read now (D171).
///
/// Its result goes where the user is looking. Settings, where they pressed Install, says
/// it in a toast while it is open; when it has been closed during the download, the
/// notification a text capture always ends with says it instead.
pub fn pack_installed() {
    use gtk::prelude::*;
    let Some(flow) = crate::capture_flow() else { return };
    glib::spawn_future_local(async move {
        let Some(outcome) = flow.read_waiting().await else { return };
        if crate::prefs::read_finished(&outcome) {
            return;
        }
        let Some(app) = gio::Application::default().and_downcast::<adw::Application>() else {
            warn!("no application to tell how the waiting read ended");
            return;
        };
        crate::notify::capture_outcome(
            &app,
            &outcome,
            crate::settings::Settings::load().notifications_enabled(),
        );
    });
}

/// Every pack, installed or not, with the size `spec/07` §2.1 wants shown.
///
/// One branch where there were two: the engine's own list and a hand-built copy of it for
/// when there was no engine. Both were the manifest with a `stat` against each row, and
/// now it is only ever that.
#[must_use]
pub fn packs() -> Vec<octosnap_ocr::Pack> {
    let home = home();
    packs::all()
        .into_iter()
        .map(|pack| octosnap_ocr::Pack {
            script: pack.script,
            bytes: pack.bytes,
            installed: packs::installed(&home, pack.script),
        })
        .collect()
}

/// A text capture is being selected: the models it will be read with are opened now, while
/// nothing waits for them (D212). A selection that comes to nothing leaves them to the timer
/// that every read does.
pub fn get_ready() {
    if !ready() {
        return;
    }
    // Read by `textpack-test.sh`.
    debug!("a text capture is being selected; the engine is got ready");
    let under_way = UnderWay::begin();
    let script = crate::settings::ocr_config().script;
    glib::spawn_future_local(async move {
        let _under_way = under_way;
        // An engine that will not open has said so in the log, and the read says it to the user.
        drop(gio::spawn_blocking(move || engine().map(|engine| engine.get_ready(script))).await);
    });
}

/// Reads a capture, on a worker thread.
///
/// **Opening the engine, the decode and both models** run off the main loop: `spec/10` §7
/// allows a second and a half for a region, and a second and a half of a frozen shell is
/// not a trade anyone would make.
///
/// # Errors
/// The message to show the user, already phrased for them.
pub async fn read(path: &Path, script: Option<Script>) -> Result<Read, String> {
    let path = path.to_path_buf();
    let _under_way = UnderWay::begin();
    let joined = gio::spawn_blocking(move || {
        // The file before the engine: a capture that cannot be read fails at once, and
        // opens nothing.
        let image = gray_of(&path)?;
        let engine = engine()?;
        Reader::new(engine).scan(&image, script).map_err(|why| format!("{why}"))
    })
    .await;
    match joined {
        Ok(read) => read,
        Err(_) => Err("the reader stopped unexpectedly".to_owned()),
    }
}

/// The picture in a file, as the models take it. Its four bytes a pixel, 9 MB of a full
/// screen, are let go here rather than held for as long as the models take.
///
/// A capture is a PNG. A file that somebody names may be a JPEG or a WebP, which GTK reads.
fn gray_of(path: &Path) -> Result<Gray, String> {
    let gray = match Frame::read(path) {
        Ok(frame) => Gray::from_rgba(frame.width(), frame.height(), frame.pixels()),
        Err(why) => {
            let (width, height, rgba) =
                crate::history::reader::rgba_of(path).map_err(|_| why.to_string())?;
            let size = |n: usize| u32::try_from(n).map_err(|e| e.to_string());
            Gray::from_rgba(size(width)?, size(height)?, &rgba)
        }
    };
    gray.map_err(|why| why.to_string())
}

/// The words in a picture already in memory, each with its box, on a worker thread.
///
/// The editor's Redact Sensitive Info (`ANN-26`, D178) reads the picture it has open,
/// which may never have been a file, and wants the boxes rather than the text: so no
/// codes, and no shaping into lines.
///
/// # Errors
/// The message to show the user, already phrased for them.
pub async fn words(
    width: usize,
    height: usize,
    rgba: Vec<u8>,
    script: Option<Script>,
) -> Result<Vec<Word>, String> {
    words_at(width, height, rgba, script, Pace::Waited).await
}

/// [`words`] for the history's reader, which nobody is waiting for: on one thread.
///
/// # Errors
/// As [`words`].
pub async fn words_in_background(
    width: usize,
    height: usize,
    rgba: Vec<u8>,
    script: Option<Script>,
) -> Result<Vec<Word>, String> {
    words_at(width, height, rgba, script, Pace::Background).await
}

async fn words_at(
    width: usize,
    height: usize,
    rgba: Vec<u8>,
    script: Option<Script>,
    pace: Pace,
) -> Result<Vec<Word>, String> {
    let _under_way = UnderWay::begin();
    let joined = gio::spawn_blocking(move || {
        let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
            return Err("the picture is too large to read".to_owned());
        };
        let image = Gray::from_rgba(width, height, &rgba).map_err(|why| format!("{why}"))?;
        drop(rgba);
        engine()?.read(&image, script, pace).map_err(|why| format!("{why}"))
    })
    .await;
    match joined {
        Ok(words) => words,
        Err(_) => Err("the reader stopped unexpectedly".to_owned()),
    }
}

/// What `spec/08` §1's "Keep line breaks" switch means here.
#[must_use]
pub const fn breaks(keep: bool) -> Breaks {
    if keep { Breaks::Keep } else { Breaks::Join }
}

/// What `spec/08` §1's "Language [Automatically Detect Language]" row offers.
///
/// A script or the absence of one, rather than `Option<Script>` with a name hung off it,
/// because the settings row is a list of things the user picks from and this one is as real
/// a choice as the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Auto,
    Only(Script),
}

impl Language {
    /// Auto first, then the scripts in `Script::ALL`'s order.
    pub const ALL: [Self; 7] = [
        Self::Auto,
        Self::Only(Script::Latin),
        Self::Only(Script::Cyrillic),
        Self::Only(Script::Cjk),
        Self::Only(Script::Korean),
        Self::Only(Script::Arabic),
        Self::Only(Script::Devanagari),
    ];

    /// The value in `ocr-language`.
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Only(script) => script.tag(),
        }
    }

    /// The row's label. `spec/08` §1 gives the first one its wording.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Auto => "Automatically Detect Language",
            Self::Only(script) => script.name(),
        }
    }
}

/// `spec/08` §1's Advanced > Text Recognition, as the capture path uses it.
///
/// Read through [`crate::settings::ocr_config`], which is where every other GSettings
/// read in this app lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// `None` is `spec/07` §2.1's "Automatically Detect Language".
    pub script: Option<Script>,
    pub breaks: Breaks,
    /// Whether the result window makes addresses clickable.
    pub links: bool,
    /// `ui-sounds`, which `spec/08` §1 groups OCR's cue under.
    pub sounds: bool,
}

impl Default for Config {
    /// `spec/08` §1's own defaults: auto, line breaks **off**, links on.
    ///
    /// Line breaks off is `Breaks::Join` and not the library's `Breaks::default()`. The
    /// library defaults to keeping them because that is what the pixels said; the
    /// *setting* defaults to joining them because what people paste text into is prose.
    fn default() -> Self {
        Self { script: None, breaks: Breaks::Join, links: true, sounds: true }
    }
}

thread_local! {
    /// The last read, for the notification's **Show** action.
    ///
    /// The text rather than a path to re-read: `spec/07` §2.1's Show opens the window on
    /// *that* capture's text, and reading the PNG again would take another second and a
    /// half to arrive at the same answer -- or a different one, if the packs changed in
    /// between. One slot, because the notification has one id.
    static LAST: RefCell<Option<(Read, Config)>> = const { RefCell::new(None) };
}

/// Remembers a read so **Show** can open it.
pub fn remember(read: Read, config: Config) {
    LAST.with(|last| *last.borrow_mut() = Some((read, config)));
}

/// The last read, if there has been one this session.
#[must_use]
pub fn last() -> Option<(Read, Config)> {
    LAST.with(|last| last.borrow().clone())
}

#[cfg(test)]
// A failing assertion should panic, so expect() is the right tool here. The
// workspace-wide ban exists to keep panics out of D-Bus handlers, not out of tests.
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Writes both of a pack's files into `home/<tag>/`, the way a download does.
    fn install(home: &Path, tag: &str) {
        let directory = home.join(tag);
        std::fs::create_dir_all(&directory).expect("a pack directory");
        std::fs::write(directory.join(octosnap_ocr::packs::MODEL), b"weights").expect("model");
        std::fs::write(directory.join(octosnap_ocr::packs::METADATA), b"alphabet").expect("yml");
    }

    /// `octosnap text` takes a file, and not every file is a PNG.
    #[test]
    fn a_picture_that_is_not_a_png_is_read_too() {
        use gtk::gdk;
        use gtk::prelude::*;
        let directory = tempfile::tempdir().expect("tempdir");
        let pixels: Vec<u8> = (0..6u8).flat_map(|i| [i * 40, i * 40, i * 40, 255]).collect();
        let bytes = gtk::glib::Bytes::from_owned(pixels.clone());
        let texture = gdk::MemoryTexture::new(3, 2, gdk::MemoryFormat::R8g8b8a8, &bytes, 12);
        let (png, tiff) = (directory.path().join("a.png"), directory.path().join("a.tiff"));
        texture.save_to_png(&png).expect("a PNG");
        texture.save_to_tiff(&tiff).expect("a TIFF");
        let wanted = Gray::from_rgba(3, 2, &pixels).expect("gray");
        for file in [&png, &tiff] {
            let gray = gray_of(file).expect("read");
            assert_eq!((gray.width(), gray.height()), (3, 2));
            assert_eq!(gray.pixels(), wanted.pixels(), "{}", file.display());
        }
        std::fs::write(&png, b"no picture").expect("written");
        assert!(gray_of(&png).is_err());
    }

    /// D171: the pack Settings points at.
    #[test]
    fn the_suggested_pack_is_the_chosen_script_then_the_users_language() {
        let none: [&str; 0] = [];
        assert_eq!(suggested(None, &none), Script::Latin, "nothing to go on reads Latin");
        assert_eq!(suggested(None, &["C"]), Script::Latin);
        assert_eq!(suggested(None, &["de_CH.UTF-8", "de_CH", "de", "C"]), Script::Latin);
        assert_eq!(suggested(None, &["ja_JP.UTF-8", "ja", "C"]), Script::Cjk);
        assert_eq!(suggested(None, &["ko_KR.UTF-8"]), Script::Korean);
        assert_eq!(suggested(None, &["uk_UA.UTF-8"]), Script::Cyrillic);
        assert_eq!(suggested(None, &["fa_IR"]), Script::Arabic);
        assert_eq!(suggested(None, &["hi_IN.UTF-8"]), Script::Devanagari);
        assert_eq!(suggested(None, &["C", "ru_RU"]), Script::Cyrillic, "C is no language");
        assert_eq!(
            suggested(Some(Script::Arabic), &["ja_JP.UTF-8"]),
            Script::Arabic,
            "a script chosen in Settings wins over the locale"
        );
    }

    /// Settings' list is written out, so that its order is a choice. A script left out of it
    /// could be installed and never picked.
    #[test]
    fn every_script_with_a_pack_can_be_chosen_in_settings() {
        let listed: Vec<Script> = Language::ALL
            .into_iter()
            .filter_map(|language| match language {
                Language::Auto => None,
                Language::Only(script) => Some(script),
            })
            .collect();
        assert_eq!(listed, Script::ALL);
    }

    #[test]
    fn a_home_with_nothing_in_it_is_not_ready() {
        let home = tempfile::tempdir().expect("tempdir");
        assert!(!ready_in(home.path()));
    }

    #[test]
    fn a_detection_model_and_one_script_is_ready() {
        let home = tempfile::tempdir().expect("tempdir");
        install(home.path(), octosnap_ocr::packs::DETECT.tag);
        install(home.path(), Script::Latin.tag());
        assert!(ready_in(home.path()));
    }

    /// The case D97 exists to keep right. A pack is downloaded with the detection model,
    /// so `latin/` without `detect/` is an interrupted download -- and D85's "no language
    /// pack is installed", which sends the user to Settings, is what to say about it.
    #[test]
    fn a_script_pack_with_no_detection_model_is_an_unfinished_download() {
        let home = tempfile::tempdir().expect("tempdir");
        install(home.path(), Script::Latin.tag());
        assert!(!ready_in(home.path()), "half a download is not something to read with");
    }

    /// And the other half: a detection model on its own reads nothing, because there is no
    /// alphabet to decode into.
    #[test]
    fn a_detection_model_with_no_script_pack_is_not_ready_either() {
        let home = tempfile::tempdir().expect("tempdir");
        install(home.path(), octosnap_ocr::packs::DETECT.tag);
        assert!(!ready_in(home.path()));
    }
}
