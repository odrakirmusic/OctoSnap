// SPDX-License-Identifier: GPL-3.0-or-later

//! Capture history: the store and its janitor (`HIS-01`–`HIS-04`, `spec/07` §4.1,
//! `spec/04` §7).
//!
//! The record is `core::history`; this is the directory it describes and the two jobs
//! that keep it honest. **A directory per capture** under
//! `~/.local/share/octosnap/history/<id>/`, holding the spool's PNG and JSON twin as they
//! were, a thumbnail, and `entry.json` (`docs/decisions.md` D64: a database would be a
//! second serialisation of the same struct that can disagree with the files it indexes).
//!
//! **Filing is a hard link, not a move.** A card that closed because Annotate opened the
//! editor, or because a drag succeeded, closed while something else was still reading its
//! file -- the editor holds the path for the life of its window, and a drop target reads
//! the URI at its own pace. Moving the file out from under either would be a bug the user
//! meets as "the picture vanished". So the history takes a link (a copy where the file
//! system has no links) and the spool copy is removed at once only when nothing can be
//! reading it; the **janitor** removes the rest later, once no window holds the path.
//!
//! The janitor's second job is the recovery `spec/10` §8 asks for: a spool file with a
//! twin and no card -- the app crashed between the capture and the card, or was killed
//! with cards open -- is filed at launch rather than left in the cache for ever. That is
//! also what turns the spool of a build from before this milestone into history.

pub mod reader;
mod search;
pub mod strip;
pub mod thumbnail;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use gtk::{gio, glib};
use octosnap_core::CaptureResult;
use octosnap_core::history::{self as core, ENTRY_FILE, Entry, Retention, THUMB_FILE};
use octosnap_media::reel;
use tracing::{debug, info, warn};

/// How long a spool file with no card has to be before the janitor treats it as
/// abandoned rather than as a capture on its way to becoming a card.
const ABANDONED_AFTER_US: u64 = 60 * 1_000_000;
/// How long a spool PNG *without a twin* -- an editor's export, which is derived from a
/// capture rather than being one -- is kept once nothing holds it. A day, because a
/// drop target or a pin can still be reading it for as long as a session lasts.
const DERIVED_KEPT_US: u64 = 24 * 3600 * 1_000_000;
/// How long a file that was dragged out of a card or a pin stays in the spool ([`History::lend`]).
const LENT_FOR_US: u64 = 10 * 60 * 1_000_000;
/// How long the pictures unpacked from an opened project are kept in the cache once nothing
/// holds them. They are copies of what the project file holds: opening it again unpacks
/// them again.
const UNPACKED_KEPT_US: u64 = 7 * 24 * 3600 * 1_000_000;
/// How often the janitor runs after the one at launch (`spec/07` §4.1: "at launch and
/// hourly").
const JANITOR_INTERVAL_S: u32 = 3600;
/// And once more this long after a start, for a capture whose card went with the last
/// process. It was too young for the run at the start ([`ABANDONED_AFTER_US`]), and was
/// missing from the history for an hour (D218).
const JANITOR_AGAIN_S: u32 = 90;
/// Where a directory waits to be removed: a recording's frames in the store or the spool
/// ([`discard_reel`]), an opened project's pictures in the cache ([`History::sweep_projects`]).
/// No entry and no capture, so nothing that reads either sees it.
const RETIRED: &str = ".removing";

/// Where every closed capture goes, and what the strip and "Restore recently closed" read.
pub struct History {
    root: PathBuf,
    spool: PathBuf,
    /// Newest first, as the strip shows them.
    entries: RefCell<Vec<Entry>>,
    retention: Cell<Retention>,
    keep_saved: Cell<bool>,
    listeners: RefCell<Vec<Box<dyn Fn() -> bool>>>,
    /// What [`Self::start_janitor`] was told answers the paths windows still hold, for a
    /// sweep between its hourly runs ([`Self::sweep_now`]).
    open: RefCell<Option<Open>>,
    /// What was dragged out, and when ([`Self::lend`]).
    lent: RefCell<HashMap<PathBuf, u64>>,
    /// Which captures have been read, and what was read in them once it has been searched
    /// (`HIS-05`, `search.rs`).
    texts: search::Texts,
}

/// Answers every path some window still holds.
type Open = Rc<dyn Fn() -> HashSet<PathBuf>>;

impl std::fmt::Debug for History {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("History")
            .field("root", &self.root)
            .field("entries", &self.entries.borrow().len())
            .field("retention", &self.retention.get())
            .finish_non_exhaustive()
    }
}

impl History {
    /// `spec/07` §4.1's `~/.local/share/octosnap/history/`.
    #[must_use]
    pub fn default_root() -> PathBuf {
        glib::user_data_dir().join("octosnap").join("history")
    }

    /// `spec/10` §4's spool, where captures live while they have a card: the extension's
    /// `spool.ts` writes here and a restore puts files back here.
    #[must_use]
    pub fn default_spool() -> PathBuf {
        glib::user_cache_dir().join("octosnap").join("spool")
    }

    /// Opens the store, reading every entry it holds. An entry that cannot be read is
    /// skipped and reported rather than deleted: the files are the user's captures and
    /// the record is the recovery path, so a bad record must not take them with it.
    pub fn open(root: PathBuf, spool: PathBuf, retention: Retention, keep_saved: bool) -> Rc<Self> {
        let started = std::time::Instant::now();
        if let Err(e) = std::fs::create_dir_all(&root) {
            warn!(root = %root.display(), "could not create the history directory: {e}");
        }
        make_private(&root);
        // The extension makes the spool when it writes the first capture; one already
        // there is made private here as well, whoever made it.
        if spool.is_dir() {
            make_private(&spool);
        }
        // What a removal was still on when the app last stopped. Never through a link, the
        // bin turned into one or the folder of projects: what is behind it is not the
        // app's to remove.
        let projects = spool.parent().map(|cache| cache.join("projects"));
        let projects = projects.filter(|dir| is_real_dir(dir));
        for base in
            [Some(root.as_path()), Some(spool.as_path()), projects.as_deref()].into_iter().flatten()
        {
            let bin = base.join(RETIRED);
            if is_real_dir(&bin)
                && let Ok(left) = std::fs::read_dir(&bin)
            {
                for dir in left.flatten() {
                    remove_on_a_worker(dir.path());
                }
            }
        }
        let mut entries = Vec::new();
        let mut unreadable = 0usize;
        if let Ok(dirs) = std::fs::read_dir(&root) {
            for dir in dirs.flatten() {
                let record = dir.path().join(ENTRY_FILE);
                if !record.is_file() {
                    continue;
                }
                match std::fs::read(&record).map_err(|e| e.to_string()).and_then(|bytes| {
                    serde_json::from_slice::<Entry>(&bytes).map_err(|e| e.to_string())
                }) {
                    Ok(entry) => entries.push(entry),
                    Err(e) => {
                        unreadable += 1;
                        warn!(record = %record.display(), "skipping an unreadable history record: {e}");
                    }
                }
            }
        }
        core::sort_newest_first(&mut entries);
        let ms = started.elapsed().as_millis();
        info!(root = %root.display(), entries = entries.len(), unreadable, retention = retention.label(), ms, "history opened");
        Rc::new(Self {
            root,
            spool,
            entries: RefCell::new(entries),
            retention: Cell::new(retention),
            keep_saved: Cell::new(keep_saved),
            listeners: RefCell::new(Vec::new()),
            open: RefCell::new(None),
            lent: RefCell::default(),
            texts: search::Texts::default(),
        })
    }

    /// Every entry, newest first.
    #[must_use]
    pub fn entries(&self) -> Vec<Entry> {
        self.entries.borrow().clone()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.borrow().len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.borrow().is_empty()
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<Entry> {
        self.entries.borrow().iter().find(|e| e.id == id).cloned()
    }

    /// The capture an entry stands for, read from its twin, without taking it out --
    /// for Copy and Save as…, which leave the entry where it is.
    #[must_use]
    pub fn capture_of(&self, id: &str) -> Option<CaptureResult> {
        let entry = self.get(id)?;
        let mut capture = read_capture(&entry)?;
        // The twin says where the file was when it was filed -- the spool, which no longer
        // has it. A recording's GIF not yet written is written here, from the frames filed
        // beside it (D113).
        capture.path.clone_from(&entry.path);
        if let Some(meta) = &entry.meta_path {
            capture.meta_path.clone_from(meta);
        }
        Some(capture)
    }

    /// The most recently *filed* entry -- what "Restore recently closed" brings back.
    /// Filing order, not capture order: the card closed last is the one the user just
    /// lost, whatever its capture's age.
    #[must_use]
    pub fn last_filed(&self) -> Option<Entry> {
        self.entries.borrow().iter().max_by_key(|e| (e.filed_at, e.id.clone())).cloned()
    }

    #[must_use]
    pub fn retention(&self) -> Retention {
        self.retention.get()
    }

    /// `spec/04` §7: whether a closing card's capture is filed at all.
    #[must_use]
    pub fn files(&self, saved: bool) -> bool {
        core::files(saved, self.keep_saved.get())
    }

    /// The Preferences dialog changed a history setting. A shorter retention purges now.
    pub fn set_policy(&self, retention: Retention, keep_saved: bool) {
        let changed = self.retention.replace(retention) != retention;
        self.keep_saved.set(keep_saved);
        if changed {
            info!(retention = retention.label(), "history retention changed");
            self.purge(now_us());
        }
    }

    /// Runs `listener` after every change to the entries, for the strip, for as long as it
    /// answers `true`. A strip that has closed answers `false` and is let go; every strip
    /// ever opened used to stay on the list for the life of the service (D139).
    pub fn connect_changed(&self, listener: impl Fn() -> bool + 'static) {
        self.listeners.borrow_mut().push(Box::new(listener));
    }

    fn changed(&self) {
        // Out of the cell while they run, so a listener that connects another does not find
        // the list borrowed. One connected meanwhile goes after the ones kept.
        let listeners = std::mem::take(&mut *self.listeners.borrow_mut());
        let mut kept: Vec<_> = listeners.into_iter().filter(|listener| listener()).collect();
        let mut listeners = self.listeners.borrow_mut();
        kept.append(&mut listeners);
        *listeners = kept;
    }

    /// Files a capture: its files linked into a directory of their own, a record beside
    /// them, a thumbnail on the way.
    ///
    /// `keep_source` leaves the spool copy where it is, for a card that closed because
    /// something else took the file (see the module note); the janitor removes it once
    /// nothing holds it. An entry with the same id -- a capture restored and closed again
    /// -- is replaced.
    pub fn file(
        &self,
        capture: &CaptureResult,
        saved_to: Option<&Path>,
        project: Option<&Path>,
        keep_source: bool,
    ) -> Option<Entry> {
        let id = core::id_of(capture)?;
        let dir = core::entry_dir(&self.root, &id)?;
        // Nothing to file -- a second holder of a capture another card has filed and
        // removed already -- must not cost the entry that has the files.
        if !capture.path.exists() && !reel::is_reel(&reel::beside(&capture.path)) {
            warn!(id, path = %capture.path.display(), "nothing to file: the capture's file is gone");
            return None;
        }
        if dir.exists() {
            debug!(id, "replacing an earlier history entry for the same capture");
            let _ = remove_entry_dir(&dir, &self.root);
        }
        if let Err(e) = std::fs::create_dir_all(&dir) {
            warn!(dir = %dir.display(), "could not create the history entry: {e}");
            self.not_filed(&id, &dir);
            return None;
        }
        // A capture filed again is read again: its directory, text and all, was replaced.
        self.texts.forget(&id);
        let entry = Entry::filed(capture, &dir, now_us(), saved_to, project);
        // A recording is filed as its GIF once one has been written, and as its frames until
        // then (D113): a second's frames at full size are megabytes, and the history keeps
        // a week of them.
        let linked = if capture.path.exists() {
            link_or_copy(&capture.path, &entry.path)
        } else {
            link_reel(&capture.path, &entry.path).and_then(|reel| {
                if reel { Ok(()) } else { link_or_copy(&capture.path, &entry.path) }
            })
        };
        if let Err(e) = linked {
            warn!(from = %capture.path.display(), "could not file the capture: {e}");
            self.not_filed(&id, &dir);
            return None;
        }
        if let Some(meta) = &entry.meta_path {
            if capture.meta_path.is_file() {
                if let Err(e) = link_or_copy(&capture.meta_path, meta) {
                    warn!(from = %capture.meta_path.display(), "could not file the capture's twin: {e}");
                }
            } else {
                // A capture without its twin -- an old spool, or a file the user opened.
                // Written from what the app holds, so the restore has something to read.
                write_json(meta, capture);
            }
        }
        // An entry with no record is not in the history after the next start, so with no room
        // for one the capture stays in the spool. The janitor files it again later, by its
        // twin; a capture that had no room for a twin either is there for a day.
        if !write_json(&dir.join(ENTRY_FILE), &entry) {
            self.not_filed(&id, &dir);
            return None;
        }
        if !keep_source {
            remove_spool_copy(&self.spool, &capture.path, &capture.meta_path);
        }
        thumbnail::spawn(entry.path.clone(), dir.join(THUMB_FILE));

        {
            let mut entries = self.entries.borrow_mut();
            entries.retain(|e| e.id != id);
            entries.push(entry.clone());
            core::sort_newest_first(&mut entries);
        }
        info!(
            id,
            kind = entry.kind.label(),
            saved = saved_to.is_some(),
            kept_source = keep_source,
            entries = self.len(),
            "filed in history"
        );
        self.changed();
        Some(entry)
    }

    /// Takes back what was begun of a filing that failed. An entry the same capture had goes
    /// from the list too, since its directory was removed to make way for the new one. Still
    /// listed, it told the janitor that the history has the capture, and the janitor removed
    /// the spool's copy, the only one left.
    fn not_filed(&self, id: &str, dir: &Path) {
        let _ = remove_entry_dir(dir, &self.root);
        if self.get(id).is_some() {
            self.forget(id);
        }
    }

    /// Takes an entry out of the history and puts its files back in the spool, as the
    /// capture they were: `spec/04` §7's "history/<id>/ back to a card". The saved copy's
    /// path comes with it, so the card offers Trash rather than a second Save (D47).
    pub fn take(&self, id: &str) -> Option<(CaptureResult, Option<PathBuf>)> {
        let entry = self.get(id)?;
        // An entry whose file is gone can never be restored; kept, it would be what
        // "Restore recently closed" picks every time until something newer is filed.
        if !entry.path.exists() && !reel::is_reel(&reel::beside(&entry.path)) {
            warn!(id, "the history entry's file is gone; the entry is dropped");
            self.remove_with(id, &self.held());
            return None;
        }
        let mut capture = read_capture(&entry)?;
        if let Err(e) = std::fs::create_dir_all(&self.spool) {
            warn!(spool = %self.spool.display(), "could not create the spool: {e}");
            return None;
        }
        make_private(&self.spool);
        let back = |file: &Path| -> PathBuf {
            file.file_name()
                .map_or_else(|| self.spool.join(format!("{id}.png")), |name| self.spool.join(name))
        };
        let png = back(&entry.path);
        let restored = link_reel(&entry.path, &png).and_then(|reel| {
            if reel && !entry.path.exists() { Ok(()) } else { link_or_copy(&entry.path, &png) }
        });
        if let Err(e) = restored {
            warn!(from = %entry.path.display(), "could not restore the capture: {e}");
            return None;
        }
        capture.path = png;
        capture.meta_path = match &entry.meta_path {
            Some(meta) if meta.is_file() => {
                let twin = back(meta);
                if let Err(e) = link_or_copy(meta, &twin) {
                    warn!(from = %meta.display(), "could not restore the twin: {e}");
                }
                twin
            }
            _ => capture.path.with_extension("json"),
        };
        // The twin in the spool says where the file is *now*.
        write_json(&capture.meta_path, &capture);
        // The entry's directory goes with the entry: the files are in the spool again,
        // and a capture is in exactly one place (D47). The directory is the one the id
        // names under the root, never the record's own idea of where its files are.
        if let Some(dir) = core::entry_dir(&self.root, id)
            && let Err(e) = remove_entry_dir(&dir, &self.root)
        {
            warn!(dir = %dir.display(), "could not remove the restored entry's directory: {e}");
        }
        self.forget(id);
        info!(id, "restored from history");
        Some((capture, entry.saved_path))
    }

    /// Deletes an entry and its files (`HIS-01`'s Delete).
    pub fn remove(&self, id: &str) -> bool {
        self.remove_with(id, &self.held())
    }

    /// [`Self::remove`], with what windows hold already asked. The spool copy a filing
    /// with `keep_source` left goes too, unless a window still holds it: left behind, the
    /// janitor would find a capture with a twin and no entry and file it again, and a
    /// capture the user deleted would come back.
    fn remove_with(&self, id: &str, held: &HashSet<PathBuf>) -> bool {
        let Some(entry) = self.get(id) else { return false };
        if let Some(dir) = core::entry_dir(&self.root, id)
            && let Err(e) = remove_entry_dir(&dir, &self.root)
        {
            warn!(dir = %dir.display(), "could not delete the history entry: {e}");
        }
        if let Some(name) = entry.path.file_name() {
            let path = self.spool.join(name);
            if !held.contains(&path) {
                let meta = entry
                    .meta_path
                    .as_deref()
                    .and_then(Path::file_name)
                    .map_or_else(|| path.with_extension("json"), |meta| self.spool.join(meta));
                remove_spool_copy(&self.spool, &path, &meta);
            }
        }
        self.forget(id);
        info!(id, "deleted from history");
        true
    }

    /// Where captures live while something shows them.
    #[must_use]
    pub fn spool(&self) -> &Path {
        &self.spool
    }

    /// Whether `path` is the app's own to delete: see [`owned_by`].
    #[must_use]
    pub fn owns(&self, path: &Path) -> bool {
        owned_by(&self.spool, path)
    }

    /// Leaves a file that was dragged out of a card or a pin, whose window goes with the
    /// drag, to whoever took it: a web form reads the file it was given when it is sent,
    /// not when it is dropped. The janitor keeps it for ten minutes, and a restart for an
    /// update waits as long, since the next release's janitor runs at once and knows of no
    /// drag (D218).
    pub fn lend(&self, path: &Path) {
        self.lent.borrow_mut().insert(path.to_path_buf(), now_us());
    }

    /// Whether a file that was dragged out may still have to be read.
    #[must_use]
    pub fn lends(&self) -> bool {
        !self.lent(now_us()).is_empty()
    }

    fn lent(&self, now_us: u64) -> HashSet<PathBuf> {
        let mut lent = self.lent.borrow_mut();
        lent.retain(|_, since| now_us.saturating_sub(*since) < LENT_FOR_US);
        lent.keys().cloned().collect()
    }

    /// Every path some window still holds, as [`Self::start_janitor`] was told to ask;
    /// nothing before it has been started.
    fn held(&self) -> HashSet<PathBuf> {
        let open = self.open.borrow().clone();
        open.map(|open| open()).unwrap_or_default()
    }

    /// `HIS-01`'s Clear history.
    pub fn clear(&self) -> usize {
        let ids: Vec<String> = self.entries.borrow().iter().map(|e| e.id.clone()).collect();
        let held = self.held();
        let mut removed = 0;
        for id in ids {
            if self.remove_with(&id, &held) {
                removed += 1;
            }
        }
        info!(removed, "history cleared");
        removed
    }

    /// The retention janitor: removes what has been here longer than the setting allows.
    pub fn purge(&self, now_us: u64) -> usize {
        let expired: Vec<String> =
            core::expired(&self.entries.borrow(), now_us, self.retention.get())
                .into_iter()
                .map(|e| e.id.clone())
                .collect();
        let count = expired.len();
        let held = if count > 0 { self.held() } else { HashSet::new() };
        for id in expired {
            self.remove_with(&id, &held);
        }
        if count > 0 {
            info!(count, retention = self.retention.get().label(), "history purged");
        }
        count
    }

    /// The spool janitor. `open` is every path some window still holds -- a card, a pin,
    /// an editor. A spool file already in the history loses its spool copy; one with a
    /// twin and no window, older than a minute, is a capture nothing will ever show and
    /// is filed; one with no twin -- an editor's `-annotated.png` export, derived from a
    /// capture -- is removed once it is a day old and nothing holds it, because it is not
    /// a capture and nothing else will ever clear it. One whose twin cannot be read, such as
    /// the empty one a full disk used to leave, goes the same way: it can never be filed, and
    /// a recording's is a whole folder of frames. Answers `(filed, removed)`.
    ///
    /// A recording's reel is looked after as the GIF it will be written to, `<id>.gif`,
    /// is: through that GIF's file once there is one, and through its own directory until
    /// then (D113). One whose twin knows no length was being recorded when the app ended: it
    /// is filed at once, with the length its frames have (D222).
    pub fn sweep_spool(&self, open: &HashSet<PathBuf>, now_us: u64) -> (usize, usize) {
        let Ok(files) = std::fs::read_dir(&self.spool) else { return (0, 0) };
        let lent = self.lent(now_us);
        let (mut filed, mut removed) = (0, 0);
        for file in files.flatten() {
            let found = file.path();
            // A GIF render's partial, `<id>.gif.part`, or a twin's, `<id>.json.part`. A write
            // that ends removes or renames its own, so one is left only by a write that died
            // with the app, and nothing will ever finish it. A render under way holds its
            // `<id>.gif` in `open`.
            if found.extension().is_some_and(|ext| ext == "part") {
                let whole = found.with_extension("");
                if whole.extension().is_some_and(|ext| ext == "gif" || ext == "json")
                    && !open.contains(&whole)
                    && age_us(&file, now_us) >= DERIVED_KEPT_US
                {
                    let _ = std::fs::remove_file(&found);
                    removed += 1;
                    debug!(path = %found.display(), "the leftover part of a write was removed");
                }
                continue;
            }
            let is_reel = found.extension().is_some_and(|ext| ext == reel::EXTENSION)
                && reel::is_reel(&found);
            // A still or a GIF (M5), or a GIF that is still frames; a twin beside either
            // makes it a capture.
            let path = if is_reel { found.with_extension("gif") } else { found.clone() };
            let is_capture =
                is_reel || path.extension().is_some_and(|ext| ext == "png" || ext == "gif");
            if !is_capture
                || open.contains(&path)
                || lent.contains(&path)
                || (is_reel && path.exists())
            {
                continue;
            }
            let Some(id) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
                continue;
            };
            let twin = path.with_extension("json");
            if let Some(entry) = self.get(&id) {
                // Filed while a window still held it; the window is gone. A GIF written
                // since from the frames it was filed as takes their place (D113).
                if path.is_file()
                    && !entry.path.exists()
                    && core::entry_dir(&self.root, &id).as_deref() == entry.path.parent()
                {
                    match link_or_copy(&path, &entry.path) {
                        Ok(()) => {
                            discard_reel(&reel::beside(&entry.path), &self.root);
                            debug!(id, "the history keeps the GIF written since, not its frames");
                        }
                        Err(e) => warn!(id, "could not file the GIF written since: {e}"),
                    }
                }
                let _ = std::fs::remove_file(&path);
                let _ = std::fs::remove_file(&twin);
                discard_reel(&reel::beside(&path), &self.spool);
                removed += 1;
                debug!(id, "spool copy removed; the history has it");
                continue;
            }
            let age = age_us(&file, now_us);
            // Nothing else has a twin without a length, and the recording under way is in
            // `open`, so this one's app is gone. No need to wait out the minute that keeps
            // a capture on its way to a card.
            let interrupted = is_reel.then(|| interrupted(&found, &twin)).flatten();
            if age < ABANDONED_AFTER_US && interrupted.is_none() {
                continue;
            }
            if let Some(capture) = interrupted {
                write_json(&twin, &capture);
                if self.file(&capture, None, None, false).is_some() {
                    filed += 1;
                    info!(id, "a recording the app did not live to stop was filed in history");
                    crate::recording::tell_interrupted();
                }
                continue;
            }
            // A recording's without a length has no frame, or `interrupted` had taken it.
            let capture = twin.is_file().then(|| read_twin(&twin)).flatten();
            let capture = capture.filter(|c| !is_reel || c.duration_ms.is_some());
            let Some(capture) = capture else {
                if age >= DERIVED_KEPT_US && !derived_from_held(&path, open) {
                    let _ = std::fs::remove_file(&path);
                    let _ = std::fs::remove_file(&twin);
                    discard_reel(&reel::beside(&path), &self.spool);
                    removed += 1;
                    debug!(id, "a spool file with no readable twin that nobody holds was removed");
                }
                continue;
            };
            if self.file(&capture, None, None, false).is_some() {
                filed += 1;
                info!(id, "a spool file with no card was filed in history");
            }
        }
        (filed, removed)
    }

    /// The pictures unpacked from opened projects (`qao`'s `open_project_from`), which
    /// nothing else ever clears. A project's folder goes when nothing in it has been
    /// written for a week and nothing in it is held: by an editor on the project, by a card
    /// or a pin of its export, or by a background preset saved from it. For a launch only
    /// ([`Self::start_janitor`]). Answers how many went (D216).
    ///
    /// Only a directory that is one of those, by where it is and what it is named, and
    /// never through a link: not `projects` itself turned into one, and not one inside it.
    pub fn sweep_projects(&self, open: &HashSet<PathBuf>, now_us: u64) -> usize {
        let Some(cache) = self.spool.parent() else { return 0 };
        let projects = cache.join("projects");
        if !is_real_dir(&projects) {
            return 0;
        }
        let Ok(dirs) = std::fs::read_dir(&projects) else { return 0 };
        // A held path as it is written and as it resolves, so that a cache reached through
        // a link is still recognised.
        let held: Vec<PathBuf> = open
            .iter()
            .flat_map(|path| [Some(path.clone()), path.canonicalize().ok()])
            .flatten()
            .collect();
        let mut removed = 0;
        for dir in dirs.flatten() {
            let path = dir.path();
            // The kind of the name in the folder itself, so a link is not a directory.
            if !dir.file_type().is_ok_and(|kind| kind.is_dir())
                || !is_unpacked(&dir.file_name())
                || newest_us(&path)
                    .is_none_or(|newest| now_us.saturating_sub(newest) <= UNPACKED_KEPT_US)
            {
                continue;
            }
            let resolved = path.canonicalize().ok();
            if held.iter().any(|held| {
                held.starts_with(&path)
                    || resolved.as_deref().is_some_and(|dir| held.starts_with(dir))
            }) {
                continue;
            }
            // Gone from its name at once, so that the project opened again just now is
            // unpacked afresh and not into a folder being removed. It waits inside
            // `projects`, which is private where the cache around it need not be.
            if retire(&path, &projects) {
                removed += 1;
                info!(dir = %path.display(), "an opened project's unpacked pictures were removed");
            }
        }
        removed
    }

    /// Runs the janitor now, once more after [`JANITOR_AGAIN_S`], and every hour. `open`
    /// answers which paths are still held.
    ///
    /// The unpacked projects are swept by the first run only. A picture copied out of one
    /// project and pasted into another document still names its file in the first one's
    /// folder, and no window is listed as holding that: it is on the object clipboard or
    /// inside a document. Neither outlives the app, so at launch no such name is left. A
    /// background preset's does, and `open` answers with those too.
    pub fn start_janitor(self: &Rc<Self>, open: impl Fn() -> HashSet<PathBuf> + 'static) {
        let open: Open = Rc::new(open);
        *self.open.borrow_mut() = Some(Rc::clone(&open));
        let run = {
            let history: Weak<Self> = Rc::downgrade(self);
            let open = Rc::clone(&open);
            move || {
                let Some(history) = history.upgrade() else { return glib::ControlFlow::Break };
                let started = std::time::Instant::now();
                let purged = history.purge(now_us());
                let (filed, removed) = history.sweep_spool(&open(), now_us());
                let ms = started.elapsed().as_millis();
                debug!(purged, filed, removed, ms, "janitor ran");
                glib::ControlFlow::Continue
            }
        };
        // Once soon, off the startup path, once more for what was too young then, and hourly.
        {
            let run = run.clone();
            let history: Weak<Self> = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                let _ = run();
                if let Some(history) = history.upgrade() {
                    history.sweep_projects(&open(), now_us());
                }
            });
        }
        {
            let run = run.clone();
            glib::timeout_add_seconds_local_once(JANITOR_AGAIN_S, move || {
                let _ = run();
            });
        }
        glib::timeout_add_seconds_local(JANITOR_INTERVAL_S, run);
    }

    /// The spool janitor now, not at its next hourly run: a recording's GIF has just been
    /// written from the frames the history filed it as, and the GIF takes their place
    /// (D113). Nothing before [`Self::start_janitor`] has said what windows hold.
    pub fn sweep_now(&self) {
        let Some(open) = self.open.borrow().clone() else { return };
        let (filed, removed) = self.sweep_spool(&open(), now_us());
        debug!(filed, removed, "spool swept after a recording's GIF was written");
    }

    fn forget(&self, id: &str) {
        self.entries.borrow_mut().retain(|e| e.id != id);
        self.texts.forget(id);
        self.changed();
    }
}

/// Makes a directory that holds captures readable by its owner alone (mode 0700), as the
/// extension does with the spool. The directory only: the files keep their modes. A
/// failure is logged and nothing more, because a capture must not be lost to it.
pub(crate) fn make_private(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    if let Err(e) = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)) {
        warn!(dir = %dir.display(), "could not make the directory private: {e}");
    }
}

/// Microseconds since the epoch, the clock `CaptureResult::timestamp` uses.
fn now_us() -> u64 {
    glib::real_time().unsigned_abs()
}

/// An entry's directory, gone. One that holds a recording's frames leaves as a reel does
/// ([`discard_reel`]). Otherwise removed here, twice if need be: the thumbnail filing
/// started is written into it on a worker, and a restore or a delete that comes quickly
/// enough can find that file arriving between emptying the directory and removing it.
fn remove_entry_dir(dir: &Path, root: &Path) -> std::io::Result<()> {
    let holds_frames = std::fs::read_dir(dir).is_ok_and(|files| {
        files.flatten().any(|f| f.path().extension().is_some_and(|ext| ext == reel::EXTENSION))
    });
    if holds_frames && retire(dir, root) {
        return Ok(());
    }
    std::fs::remove_dir_all(dir).or_else(|e| match e.kind() {
        std::io::ErrorKind::DirectoryNotEmpty => std::fs::remove_dir_all(dir),
        _ => Err(e),
    })
}

/// A reel's directory, gone from where it is at once and removed on a worker.
///
/// A minute of recording is up to 900 frames and hundreds of megabytes, and unlinking
/// them took the main loop for every saved, deleted or expired recording. A rename into
/// `base`'s `.removing` costs one call; what a stop of the app leaves there goes at the
/// next start. Where the rename cannot be done, the frames are removed here as before
/// (D216).
pub(crate) fn discard_reel(dir: &Path, base: &Path) {
    if dir.symlink_metadata().is_ok() && !retire(dir, base) {
        reel::remove(dir);
    }
}

/// Whether `path` is a directory itself, and not a link to one.
fn is_real_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_dir())
}

/// Moves `dir` into `base`'s `.removing` and has it removed there. Whether it went: not
/// where `.removing` is a link, which a start of the app would not clear.
fn retire(dir: &Path, base: &Path) -> bool {
    // With the clock, a name no earlier run's leftover and no other removal has.
    static TURN: AtomicU64 = AtomicU64::new(0);
    let Some(name) = dir.file_name() else { return false };
    let bin = base.join(RETIRED);
    let turn = TURN.fetch_add(1, Ordering::Relaxed);
    let to = bin.join(format!("{}.{}.{turn}", name.to_string_lossy(), now_us()));
    let moved = std::fs::create_dir_all(&bin).and_then(|()| {
        if !is_real_dir(&bin) {
            return Err(std::io::Error::other(".removing is not a directory"));
        }
        std::fs::rename(dir, &to)
    });
    if let Err(e) = &moved {
        debug!(dir = %dir.display(), "removed where it is, not moved aside: {e}");
        return false;
    }
    remove_on_a_worker(to);
    true
}

/// Removes a retired directory on a worker: one at a time, so that clearing a history of
/// recordings does not take every thread a card's picture is waiting for.
fn remove_on_a_worker(dir: PathBuf) {
    /// The directories waiting, and whether a worker is on them.
    static WAITING: Mutex<(Vec<PathBuf>, bool)> = Mutex::new((Vec::new(), false));
    let mut waiting = WAITING.lock().unwrap_or_else(PoisonError::into_inner);
    waiting.0.push(dir);
    if std::mem::replace(&mut waiting.1, true) {
        return;
    }
    gio::spawn_blocking(|| {
        loop {
            let next = {
                let mut waiting = WAITING.lock().unwrap_or_else(PoisonError::into_inner);
                let next = waiting.0.pop();
                waiting.1 = next.is_some();
                next
            };
            let Some(dir) = next else { break };
            reel::remove(&dir);
        }
    });
}

/// The reel beside the capture at `from`, linked beside `to` frame by frame, as the capture's
/// own file is (D113). `Ok(false)`, and nothing done, when `from` has no reel.
fn link_reel(from: &Path, to: &Path) -> std::io::Result<bool> {
    let (from, to) = (reel::beside(from), reel::beside(to));
    if !reel::is_reel(&from) {
        return Ok(false);
    }
    if to.exists() {
        std::fs::remove_dir_all(&to)?;
    }
    std::fs::create_dir_all(&to)?;
    for file in std::fs::read_dir(&from)? {
        let file = file?;
        link_or_copy(&file.path(), &to.join(file.file_name()))?;
    }
    Ok(true)
}

/// A hard link, or a copy where the file system refuses one (another mount, a FAT
/// drive). Either way the source is untouched.
fn link_or_copy(from: &Path, to: &Path) -> std::io::Result<()> {
    if to.exists() {
        std::fs::remove_file(to)?;
    }
    match std::fs::hard_link(from, to) {
        Ok(()) => Ok(()),
        Err(_) => std::fs::copy(from, to).map(|_| ()),
    }
}

/// Whether it was written. Why it was not is in the log.
///
/// Through a temporary name, as a recording's own description is: written in place, a disk
/// that fills leaves an empty file, or half of one, where a twin or a record should be, and
/// loses the one that was there before.
pub(crate) fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> bool {
    let bytes = match serde_json::to_vec_pretty(value) {
        Ok(bytes) => bytes,
        Err(e) => {
            warn!(path = %path.display(), "could not serialise: {e}");
            return false;
        }
    };
    let part = path.with_extension("json.part");
    let placed = std::fs::write(&part, bytes).and_then(|()| std::fs::rename(&part, path));
    if let Err(e) = placed {
        let _ = std::fs::remove_file(&part);
        warn!(path = %path.display(), "could not write: {e}");
        return false;
    }
    true
}

/// The recording in `reel` if it was never stopped: its twin, written as it began, has no
/// length, and the frames say what it is. `None` for one that was, and for one with no frame.
fn interrupted(reel: &Path, twin: &Path) -> Option<CaptureResult> {
    let capture = twin.is_file().then(|| read_twin(twin)).flatten()?;
    if capture.duration_ms.is_some() {
        return None;
    }
    let frames = reel::Reel::open(reel).ok()?;
    Some(CaptureResult { duration_ms: Some(frames.timeline().duration_ms()), ..capture })
}

fn read_twin(path: &Path) -> Option<CaptureResult> {
    match std::fs::read(path).map_err(|e| e.to_string()).and_then(|bytes| {
        serde_json::from_slice::<CaptureResult>(&bytes).map_err(|e| e.to_string())
    }) {
        Ok(capture) => Some(capture),
        Err(e) => {
            warn!(path = %path.display(), "an unreadable capture twin: {e}");
            None
        }
    }
}

/// The capture an entry stands for: its twin, or -- for an entry whose twin is gone --
/// enough of one to show a card, built from the record.
fn read_capture(entry: &Entry) -> Option<CaptureResult> {
    if let Some(capture) = entry.meta_path.as_deref().filter(|p| p.is_file()).and_then(read_twin) {
        return Some(capture);
    }
    if !entry.path.is_file() && !reel::is_reel(&reel::beside(&entry.path)) {
        warn!(id = entry.id, "the history entry's file is gone");
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    let logical = |physical: u32| (f64::from(physical) / entry.scale.max(0.01)).round() as i32;
    Some(CaptureResult {
        path: entry.path.clone(),
        meta_path: entry.path.with_extension("json"),
        mode: octosnap_core::CaptureMode::Area,
        rect: octosnap_core::Rect::new(0, 0, logical(entry.width), logical(entry.height)),
        scale: entry.scale,
        display: entry.display.clone(),
        cursor_rect: None,
        source_window: entry.source.clone(),
        window_alpha: false,
        timestamp: entry.created_at,
        confirmed_at: None,
        animation_ms: 0,
        requested_action: None,
        modifiers: 0,
        external: entry.kind == core::Kind::External,
        linebreaks: None,
        project: entry.project_path.clone(),
        // A recording's length is not in the entry's summary; the twin the card reads
        // carries it. History rebuilds enough to reopen, and the card reads the file.
        duration_ms: None,
    })
}

/// Deletes the spool's copy of a filed capture: the PNG and its twin, and a recording's
/// reel. Only what is the app's own ([`owned_by`]): a capture's paths come from a D-Bus
/// caller, a twin or a record, and naming a file elsewhere must not get it deleted.
fn remove_spool_copy(spool: &Path, path: &Path, meta_path: &Path) {
    for path in [path, meta_path] {
        if !owned_by(spool, path) {
            if path.exists() {
                warn!(path = %path.display(), "not removed: outside the app's own directories");
            }
            continue;
        }
        match std::fs::remove_file(path) {
            Ok(()) => debug!(path = %path.display(), "spool copy removed"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => warn!(path = %path.display(), "could not remove the spool copy: {e}"),
        }
    }
    let reel = reel::beside(path);
    if owned_by(spool, &reel) {
        discard_reel(&reel, spool);
    }
}

/// Whether `path` is a file of the app's own, one it may delete: in the spool, or in the
/// cache of opened projects beside it (`qao`'s `open_project_from`), and not the
/// directory itself. The directory the file is in is resolved, so that neither `..` nor a
/// link out of the spool makes something elsewhere look like it is inside.
#[must_use]
pub fn owned_by(spool: &Path, path: &Path) -> bool {
    use std::path::Component;
    if path.file_name().is_none()
        || path.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return false;
    }
    let Some(Ok(parent)) = path.parent().map(Path::canonicalize) else { return false };
    let projects = spool.parent().map(|cache| cache.join("projects"));
    [Some(spool.to_path_buf()), projects]
        .into_iter()
        .flatten()
        .filter_map(|base| base.canonicalize().ok())
        .any(|base| parent.starts_with(base))
}

/// How long ago, in microseconds before `now_us`, a spool file was last written. The
/// greatest age when that cannot be read, so a file the janitor cannot date is not kept
/// for ever.
fn age_us(file: &std::fs::DirEntry, now_us: u64) -> u64 {
    file.metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(u64::MAX, |d| {
            now_us.saturating_sub(u64::try_from(d.as_micros()).unwrap_or(u64::MAX))
        })
}

/// Whether `name` is one `project::unpack_name` gives: something, a dash and sixteen hex
/// digits. Anything else in the folder was not unpacked there, and is left.
fn is_unpacked(name: &std::ffi::OsStr) -> bool {
    name.to_str().and_then(|name| name.rsplit_once('-')).is_some_and(|(stem, hash)| {
        !stem.is_empty() && hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

/// When anything at or under `path` was last written, in microseconds since the epoch.
/// A link is dated as itself and never followed. `None` when any of it cannot be read,
/// which keeps the folder: what cannot be dated is not known to be old.
fn newest_us(path: &Path) -> Option<u64> {
    let meta = path.symlink_metadata().ok()?;
    let written = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    let mut newest = u64::try_from(written.as_micros()).ok()?;
    if meta.is_dir() {
        for inside in std::fs::read_dir(path).ok()? {
            newest = newest.max(newest_us(&inside.ok()?.path())?);
        }
    }
    Some(newest)
}

/// Whether `path` is a picture made for a capture a window still holds: the editor writes
/// what is pasted or dropped into it beside the capture, as `<id>-pasted-<stamp>.png`, and
/// an image object names that file for as long as the document lives -- in an editor left
/// open over a day, on a card that carries the document, in the undo stack of either.
/// Removed at a day old regardless, it was a picture missing from the next save.
fn derived_from_held(path: &Path, open: &HashSet<PathBuf>) -> bool {
    let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else { return false };
    open.iter().any(|held| {
        held.parent() == path.parent()
            && held
                .file_stem()
                .and_then(|id| id.to_str())
                .and_then(|id| stem.strip_prefix(id))
                .is_some_and(|rest| rest.starts_with('-'))
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use octosnap_core::{CaptureMode, Rect};

    fn capture(spool: &Path, id: &str) -> CaptureResult {
        let png = spool.join(format!("{id}.png"));
        std::fs::write(&png, b"not really a png").expect("spool file");
        let capture = CaptureResult {
            path: png.clone(),
            meta_path: png.with_extension("json"),
            mode: CaptureMode::Area,
            rect: Rect::new(0, 0, 40, 30),
            scale: 2.0,
            display: "eDP-1".to_owned(),
            cursor_rect: None,
            source_window: octosnap_core::SourceWindow::default(),
            window_alpha: false,
            timestamp: 5,
            confirmed_at: None,
            animation_ms: 0,
            requested_action: None,
            modifiers: 0,
            external: false,
            linebreaks: None,
            project: None,
            duration_ms: None,
        };
        write_json(&capture.meta_path, &capture);
        capture
    }

    fn store(temp: &tempfile::TempDir) -> (Rc<History>, PathBuf) {
        let spool = temp.path().join("spool");
        std::fs::create_dir_all(&spool).expect("spool dir");
        let history =
            History::open(temp.path().join("history"), spool.clone(), Retention::Week, true);
        (history, spool)
    }

    #[test]
    fn filing_links_the_files_into_a_directory_and_removes_the_spool_copy() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let capture = capture(&spool, "01A");
        let entry = history.file(&capture, None, None, false).expect("filed");
        assert_eq!(entry.id, "01A");
        assert!(entry.path.is_file(), "{}", entry.path.display());
        assert!(entry.meta_path.as_deref().is_some_and(Path::is_file));
        assert!(entry.dir().unwrap().join(ENTRY_FILE).is_file());
        assert!(!capture.path.exists(), "the spool copy is gone");
        assert!(!capture.meta_path.exists());
        assert_eq!(history.len(), 1);
        assert_eq!((entry.width, entry.height), (80, 60));
    }

    /// A full disk takes the link, which needs no room, and not the record, which does. The
    /// capture was then in the history until the next start, and nowhere after it.
    #[test]
    fn a_capture_whose_record_cannot_be_written_stays_in_the_spool() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        // The picture takes the name the record is written under, and cannot be written to.
        let mut capture = capture(&spool, "01A");
        capture.path = spool.join(ENTRY_FILE).with_extension("json.part");
        std::fs::write(&capture.path, "a picture").expect("the picture");
        let read_only = std::fs::Permissions::from_mode(0o400);
        std::fs::set_permissions(&capture.path, read_only).expect("read-only");
        assert_eq!(history.file(&capture, None, None, false), None);
        assert!(capture.path.is_file(), "the only copy there is");
        assert!(capture.meta_path.is_file());
        assert_eq!(history.len(), 0);
        assert_eq!(std::fs::read_dir(temp.path().join("history")).expect("a root").count(), 0);
    }

    /// The entry a capture had goes to make way for the new one. Listed all the same when the
    /// new one failed, it had the janitor remove the spool's copy, which was the last.
    #[test]
    fn a_capture_filed_again_with_no_room_is_not_lost_with_its_earlier_entry() {
        use std::os::unix::fs::PermissionsExt;
        for no_room_for_the_record in [true, false] {
            let temp = tempfile::tempdir().expect("tempdir");
            let (history, spool) = store(&temp);
            let capture = capture(&spool, "entry.json");
            history.file(&capture, None, None, true).expect("filed");
            // The same id from a file that cannot be filed: one under the name the record is
            // written under and not to be written to, or one that can be neither linked nor
            // copied.
            let mut again = capture.clone();
            if no_room_for_the_record {
                again.path = spool.join("entry.json.part");
                std::fs::write(&again.path, "a picture").expect("the picture");
                let read_only = std::fs::Permissions::from_mode(0o400);
                std::fs::set_permissions(&again.path, read_only).expect("read-only");
            } else {
                again.path = spool.join("entry.json.folder");
                std::fs::create_dir(&again.path).expect("a folder");
            }
            assert_eq!(history.file(&again, None, None, false), None);
            assert!(history.is_empty(), "its files are gone, so it is not listed");

            let later = now_us() + 2 * ABANDONED_AFTER_US;
            assert_eq!(history.sweep_spool(&HashSet::new(), later), (1, 0));
            let entry = history.get("entry.json").expect("filed again");
            assert_eq!(std::fs::read(&entry.path).expect("a picture"), b"not really a png");
        }
    }

    /// A disk that fills used to leave an empty twin, which is worse than none: the janitor
    /// tried to read it at every run and never cleared what it described.
    #[test]
    fn a_twin_that_cannot_be_written_leaves_the_one_before_or_none() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (_history, spool) = store(&temp);
        let capture = capture(&spool, "01A");
        let before = std::fs::read(&capture.meta_path).expect("a twin");
        assert!(write_json(&capture.meta_path, &capture));
        assert!(!spool.join("01A.json.part").exists());

        // Nothing can be written under a name that a folder has.
        std::fs::create_dir(spool.join("01A.json.part")).expect("a folder");
        assert!(!write_json(&capture.meta_path, &capture));
        assert_eq!(std::fs::read(&capture.meta_path).expect("a twin"), before);
        std::fs::remove_file(&capture.meta_path).expect("removed");
        assert!(!write_json(&capture.meta_path, &capture));
        assert!(!capture.meta_path.exists());
    }

    #[test]
    fn a_spool_file_with_a_twin_that_cannot_be_read_is_cleared_after_a_day() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let capture = capture(&spool, "01A");
        std::fs::write(&capture.meta_path, "").expect("an empty twin");
        // And what a write that died with the app leaves of a twin.
        let part = spool.join("01B.json.part");
        std::fs::write(&part, "{").expect("half a twin");
        let nobody = HashSet::new();
        assert_eq!(history.sweep_spool(&nobody, now_us() + 2 * ABANDONED_AFTER_US), (0, 0));
        assert!(capture.path.is_file() && part.is_file());

        let later = now_us() + DERIVED_KEPT_US + 1_000_000;
        assert_eq!(history.sweep_spool(&HashSet::from([capture.path.clone()]), later), (0, 1));
        assert!(capture.path.is_file(), "a window holds it");
        assert_eq!(history.sweep_spool(&nobody, later), (0, 1));
        assert_eq!(std::fs::read_dir(&spool).expect("the spool").count(), 0);
    }

    /// The drop target reads the file at its own pace, and no window holds it by then.
    #[test]
    fn a_file_that_was_dragged_out_is_left_for_ten_minutes() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        assert!(!history.lends());
        let capture = capture(&spool, "01D");
        history.lend(&capture.path);
        assert!(history.lends(), "a restart for an update waits");
        history.file(&capture, None, None, true).expect("filed");

        assert_eq!(history.sweep_spool(&HashSet::new(), now_us()), (0, 0));
        assert!(capture.path.is_file());
        assert_eq!(history.sweep_spool(&HashSet::new(), now_us() + LENT_FOR_US), (0, 1));
        assert!(!capture.path.exists());
        assert!(!history.lends());
    }

    /// Deleted from the history, it goes at once: a file with a twin and no entry would be
    /// filed again.
    #[test]
    fn a_file_that_was_dragged_out_goes_when_its_entry_is_deleted() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let capture = capture(&spool, "01E");
        history.lend(&capture.path);
        history.file(&capture, None, None, true).expect("filed");
        assert!(history.remove("01E"));
        assert!(!capture.path.exists());
    }

    #[test]
    fn keep_source_leaves_the_spool_copy_for_the_janitor() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let capture = capture(&spool, "01B");
        history.file(&capture, None, None, true).expect("filed");
        assert!(capture.path.is_file(), "still in the spool");
        // The janitor sees the file, sees the entry, and removes the copy -- unless a
        // window still holds the path.
        let held: HashSet<PathBuf> = [capture.path.clone()].into_iter().collect();
        assert_eq!(history.sweep_spool(&held, 0), (0, 0));
        assert!(capture.path.is_file());
        assert_eq!(history.sweep_spool(&HashSet::new(), 0), (0, 1));
        assert!(!capture.path.exists());
        assert!(!capture.meta_path.exists());
    }

    #[test]
    fn a_restore_puts_the_files_back_and_forgets_the_entry() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let capture = capture(&spool, "01C");
        let saved = temp.path().join("saved.png");
        history.file(&capture, Some(&saved), None, false).expect("filed");
        let (back, saved_to) = history.take("01C").expect("restored");
        assert_eq!(back.path, capture.path);
        assert!(back.path.is_file());
        assert!(back.meta_path.is_file());
        assert_eq!(back.rect, capture.rect);
        assert_eq!(saved_to.as_deref(), Some(saved.as_path()));
        assert!(history.is_empty());
        assert!(!temp.path().join("history/01C").exists(), "the directory is gone");
        assert!(history.take("01C").is_none());
    }

    /// D167: a render of a project is filed under Projects, and the project comes back
    /// out with it, so the restored card's Annotate still opens the project and its next
    /// close files it under Projects again.
    #[test]
    fn a_render_of_a_project_files_as_one_and_keeps_it_through_a_restore() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let project = temp.path().join("work.octosnap");
        let mut render = capture(&spool, "01P");
        render.project = Some(project.clone());
        write_json(&render.meta_path, &render);
        let entry = history.file(&render, None, None, false).expect("filed");
        assert_eq!(entry.kind, core::Kind::Project);
        assert_eq!(entry.project_path.as_deref(), Some(project.as_path()));
        assert!(core::Filter::Projects.matches(entry.kind));
        let (back, _) = history.take("01P").expect("restored");
        assert_eq!(back.project.as_deref(), Some(project.as_path()));
        let again = history.file(&back, None, None, false).expect("filed again");
        assert_eq!(again.kind, core::Kind::Project);
    }

    #[test]
    fn the_store_reopens_from_disk_newest_first_and_skips_a_bad_record() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let mut older = capture(&spool, "01D");
        older.timestamp = 1;
        let mut newer = capture(&spool, "01E");
        newer.timestamp = 9;
        history.file(&older, None, None, false).expect("filed");
        history.file(&newer, None, None, false).expect("filed");
        std::fs::create_dir_all(temp.path().join("history/01Z")).expect("dir");
        std::fs::write(temp.path().join("history/01Z").join(ENTRY_FILE), b"{ not json")
            .expect("bad record");
        drop(history);

        let reopened = History::open(temp.path().join("history"), spool, Retention::Week, true);
        let ids: Vec<String> = reopened.entries().into_iter().map(|e| e.id).collect();
        assert_eq!(ids, vec!["01E", "01D"]);
        assert!(temp.path().join("history/01Z").exists(), "a bad record is kept for a human");
    }

    #[test]
    fn purge_removes_what_retention_says_and_a_shorter_setting_purges_at_once() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let capture = capture(&spool, "01F");
        let entry = history.file(&capture, None, None, false).expect("filed");
        assert_eq!(history.purge(entry.filed_at + Retention::Day.micros() - 1), 0);
        assert_eq!(history.len(), 1);
        assert_eq!(history.purge(entry.filed_at + Retention::Week.micros()), 1);
        assert!(history.is_empty());
        assert!(!temp.path().join("history/01F").exists());
    }

    #[test]
    fn the_spool_janitor_files_an_abandoned_capture_and_leaves_a_fresh_one() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let abandoned = capture(&spool, "01G");
        let fresh = capture(&spool, "01H");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_micros()).unwrap_or(0))
            .unwrap_or(0);
        // Both files were written just now; only with the clock moved on is one abandoned.
        assert_eq!(history.sweep_spool(&HashSet::new(), now), (0, 0));
        let later = now + 2 * ABANDONED_AFTER_US;
        let held: HashSet<PathBuf> = [fresh.path.clone()].into_iter().collect();
        assert_eq!(history.sweep_spool(&held, later), (1, 0));
        assert!(history.get("01G").is_some());
        assert!(!abandoned.path.exists());
        assert!(fresh.path.is_file(), "a held file is never touched");
    }

    #[test]
    fn the_janitor_files_an_abandoned_gif_and_clears_a_twinless_trim_like_a_png() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        // A recording that fell through a crash: a GIF with its twin and no card (M5).
        let mut recording = capture(&spool, "01R");
        let gif = spool.join("01R.gif");
        std::fs::rename(&recording.path, &gif).expect("rename to gif");
        recording.path = gif.clone();
        recording.mode = CaptureMode::Record;
        recording.duration_ms = Some(3_000);
        write_json(&recording.meta_path, &recording);
        // And the GIF editor's export beside it, derived and twinless.
        let trim = spool.join("01R-trim.gif");
        std::fs::write(&trim, b"derived").expect("trim");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_micros()).unwrap_or(0))
            .unwrap_or(0);
        assert_eq!(history.sweep_spool(&HashSet::new(), now), (0, 0));
        assert_eq!(history.sweep_spool(&HashSet::new(), now + 2 * ABANDONED_AFTER_US), (1, 0));
        assert!(history.get("01R").is_some(), "the abandoned recording was filed");
        assert!(!gif.exists());
        assert!(trim.is_file(), "a trim is kept for a day like an annotated export");
        assert_eq!(history.sweep_spool(&HashSet::new(), now + DERIVED_KEPT_US + 1), (0, 1));
        assert!(!trim.exists());
        assert!(history.get("01R-trim").is_none(), "a trim is never filed as a capture");
    }

    /// A recording as it stops (D113): its twin says `<id>.gif`, and the GIF is still the
    /// frames in `<id>.reel` beside it.
    fn recording(spool: &Path, id: &str) -> CaptureResult {
        let mut recording = capture(spool, id);
        std::fs::remove_file(&recording.path).expect("no PNG");
        recording.path = spool.join(format!("{id}.gif"));
        recording.mode = CaptureMode::Record;
        recording.duration_ms = Some(300);
        write_json(&recording.meta_path, &recording);
        crate::recording::render::tests::write_reel(&reel::beside(&recording.path), 3);
        recording
    }

    fn frames_in(dir: &Path) -> usize {
        std::fs::read_dir(dir).map_or(0, |files| {
            files.flatten().filter(|f| f.path().extension().is_some_and(|ext| ext == "png")).count()
        })
    }

    #[test]
    fn a_recording_still_in_frames_is_filed_and_restored_as_its_frames() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let recording = recording(&spool, "01G");
        let entry = history.file(&recording, None, None, false).expect("filed");
        assert!(!entry.path.exists(), "no GIF was written to file it");
        assert_eq!(frames_in(&reel::beside(&entry.path)), 3);
        assert!(!reel::beside(&recording.path).exists(), "the spool's frames went with it");
        assert!(!recording.meta_path.exists());
        // The strip's Copy and Save as… read it where it is now, not where it was.
        let filed = history.capture_of("01G").expect("readable");
        assert_eq!(filed.path, entry.path);
        assert_eq!(filed.mode, CaptureMode::Record);

        let (back, _) = history.take("01G").expect("restored");
        assert_eq!(back.path, recording.path);
        assert!(!back.path.exists());
        assert!(reel::is_reel(&reel::beside(&back.path)));
        assert_eq!(frames_in(&reel::beside(&back.path)), 3);
        assert!(!temp.path().join("history/01G").exists(), "the directory is gone");

        // Written since: the GIF is filed, and the frames it was written from are not.
        std::fs::write(&back.path, b"GIF89a").expect("a GIF");
        let entry = history.file(&back, None, None, false).expect("filed again");
        assert!(entry.path.is_file());
        assert!(!reel::beside(&entry.path).exists(), "a week of frames is not kept for a GIF");
        assert!(!back.path.exists() && !reel::beside(&back.path).exists());
    }

    #[test]
    fn the_janitor_looks_after_a_reel_as_the_gif_it_will_be_written_to() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let now = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| u64::try_from(d.as_micros()).unwrap_or(0))
                .unwrap_or(0)
        };

        // Filed while a render still reads its frames (a card closed untouched, D113):
        // left while the GIF is held; once it is not, the GIF the render wrote takes the
        // frames' place in the history, and the spool copy goes.
        let rendered = recording(&spool, "01H");
        let entry = history.file(&rendered, None, None, true).expect("filed");
        let frames = reel::beside(&rendered.path);
        let held: HashSet<PathBuf> = [rendered.path.clone()].into_iter().collect();
        assert_eq!(history.sweep_spool(&held, now()), (0, 0));
        assert!(reel::is_reel(&frames), "a render still reads them");
        std::fs::write(&rendered.path, b"GIF89a").expect("the render's GIF");
        assert_eq!(history.sweep_spool(&HashSet::new(), now()), (0, 1));
        assert!(entry.path.is_file(), "the history has the GIF");
        assert!(!reel::beside(&entry.path).exists(), "and not the frames");
        assert!(!frames.exists() && !rendered.path.exists());
        assert!(!rendered.meta_path.exists());

        // A recording nothing ever showed -- a crash between Stop and its card: filed,
        // frames and all, once it has been abandoned.
        let abandoned = recording(&spool, "01I");
        assert_eq!(history.sweep_spool(&HashSet::new(), now()), (0, 0));
        assert_eq!(history.sweep_spool(&HashSet::new(), now() + 2 * ABANDONED_AFTER_US), (1, 0));
        let entry = history.get("01I").expect("filed");
        assert_eq!(frames_in(&reel::beside(&entry.path)), 3);
        assert!(!reel::beside(&abandoned.path).exists());

        // One the app did not live to stop (D222): its twin is from its start and has no
        // length. Left while it is being recorded, and filed by the next start's first run.
        let cut_off = recording(&spool, "01K");
        write_json(&cut_off.meta_path, &CaptureResult { duration_ms: None, ..cut_off.clone() });
        let held: HashSet<PathBuf> = [cut_off.path.clone()].into_iter().collect();
        assert_eq!(history.sweep_spool(&held, now() + 2 * ABANDONED_AFTER_US), (0, 0));
        assert_eq!(history.sweep_spool(&HashSet::new(), now()), (1, 0));
        let entry = history.get("01K").expect("filed");
        assert_eq!(frames_in(&reel::beside(&entry.path)), 3);
        let length =
            reel::Reel::open(&reel::beside(&entry.path)).expect("whole").timeline().duration_ms();
        assert_eq!(history.capture_of("01K").and_then(|c| c.duration_ms), Some(length));
        assert!(length > 0 && !cut_off.meta_path.exists());

        // And one that has no frame yet is nothing to file.
        let empty = recording(&spool, "01L");
        write_json(&empty.meta_path, &CaptureResult { duration_ms: None, ..empty.clone() });
        for file in std::fs::read_dir(reel::beside(&empty.path)).expect("frames").flatten() {
            if file.path().extension().is_some_and(|ext| ext == "png") {
                std::fs::remove_file(file.path()).expect("removed");
            }
        }
        assert_eq!(history.sweep_spool(&HashSet::new(), now() + 2 * ABANDONED_AFTER_US), (0, 0));
        assert_eq!(history.sweep_spool(&HashSet::new(), now() + 2 * DERIVED_KEPT_US), (0, 1));
        assert!(history.get("01L").is_none() && !empty.meta_path.exists());

        // Frames with no twin to say what they are: a day, like any derived file.
        let stray = spool.join("01J.reel");
        crate::recording::render::tests::write_reel(&stray, 1);
        assert_eq!(history.sweep_spool(&HashSet::new(), now()), (0, 0));
        assert!(reel::is_reel(&stray));
        assert_eq!(history.sweep_spool(&HashSet::new(), now() + 2 * DERIVED_KEPT_US), (0, 1));
        assert!(!stray.exists());
        assert!(history.get("01J").is_none(), "stray frames are never filed as a capture");
    }

    /// Waits for the worker to have removed everything retired under `base`.
    fn emptied(base: &Path) -> bool {
        (0..500).any(|_| {
            let left = std::fs::read_dir(base.join(RETIRED)).map_or(0, Iterator::count);
            if left > 0 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            left == 0
        })
    }

    /// Frames leave the store and the spool at once, by a rename, and are removed behind
    /// it: from a filing, a delete, and whatever a stop of the app left half removed.
    #[test]
    fn a_recordings_frames_are_gone_at_once_and_removed_on_a_worker() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let root = temp.path().join("history");
        let recording = recording(&spool, "01W");
        let entry = history.file(&recording, None, None, false).expect("filed");
        assert!(!reel::beside(&recording.path).exists(), "the spool's frames are gone at once");
        assert!(emptied(&spool));
        assert_eq!(frames_in(&reel::beside(&entry.path)), 3, "the history's own are untouched");

        assert!(history.remove("01W"));
        assert!(!root.join("01W").exists(), "the entry is gone at once");
        assert!(emptied(&root));
        assert_eq!(history.sweep_spool(&HashSet::new(), u64::MAX), (0, 0));

        for base in [&root, &spool] {
            crate::recording::render::tests::write_reel(&base.join(RETIRED).join("left"), 2);
        }
        let reopened = History::open(root.clone(), spool.clone(), Retention::Week, true);
        assert!(reopened.is_empty(), "nothing retired is read as an entry");
        assert!(emptied(&root) && emptied(&spool));
    }

    #[test]
    fn a_twinless_export_is_removed_only_after_a_day_and_only_when_nothing_holds_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let export = spool.join("01K-annotated.png");
        std::fs::write(&export, b"derived").expect("export");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_micros()).unwrap_or(0))
            .unwrap_or(0);
        // Fresh: kept. A day old but held by a pin: kept. A day old and free: gone.
        assert_eq!(history.sweep_spool(&HashSet::new(), now), (0, 0));
        assert!(export.is_file());
        let later = now + DERIVED_KEPT_US + 1;
        let held: HashSet<PathBuf> = [export.clone()].into_iter().collect();
        assert_eq!(history.sweep_spool(&held, later), (0, 0));
        assert!(export.is_file());
        assert_eq!(history.sweep_spool(&HashSet::new(), later), (0, 1));
        assert!(!export.exists());
        assert!(history.is_empty(), "a derived file is never filed as a capture");
    }

    /// A GIF render that died with the app leaves `<id>.gif.part`: gone after a day, like
    /// any derived file, but never while a render holds its GIF.
    #[test]
    fn a_dead_renders_part_is_removed_after_a_day_unless_a_render_holds_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let part = spool.join("01P.gif.part");
        std::fs::write(&part, b"GIF89a half").expect("part");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_micros()).unwrap_or(0))
            .unwrap_or(0);
        assert_eq!(history.sweep_spool(&HashSet::new(), now), (0, 0));
        assert!(part.is_file(), "fresh: a render may still be writing it");
        let later = now + DERIVED_KEPT_US + 1;
        let rendering: HashSet<PathBuf> = [spool.join("01P.gif")].into_iter().collect();
        assert_eq!(history.sweep_spool(&rendering, later), (0, 0));
        assert!(part.is_file(), "a render under way holds it");
        assert_eq!(history.sweep_spool(&HashSet::new(), later), (0, 1));
        assert!(!part.exists());
        assert!(history.is_empty());
    }

    /// A picture pasted into an editor is written beside the capture and named by an image
    /// object for as long as the document lives, so it stays for as long as a window holds
    /// that capture -- and goes like any derived file once none does.
    #[test]
    fn a_picture_pasted_into_a_held_capture_is_kept_past_its_day() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let capture = spool.join("01L.png");
        let pasted = spool.join("01L-pasted-1757500000000000.png");
        // Another capture's, whose id only starts the same way: not this one's to keep.
        let other = spool.join("01LX-pasted-1757500000000000.png");
        for file in [&pasted, &other] {
            std::fs::write(file, b"derived").expect("a derived file");
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_micros()).unwrap_or(0))
            .unwrap_or(0);
        let later = now + DERIVED_KEPT_US + 1;

        let held: HashSet<PathBuf> = [capture].into_iter().collect();
        assert_eq!(history.sweep_spool(&held, later), (0, 1));
        assert!(pasted.is_file(), "the editor's document still names it");
        assert!(!other.exists());

        assert_eq!(history.sweep_spool(&HashSet::new(), later), (0, 1));
        assert!(!pasted.exists());
    }

    fn epoch_us(time: std::time::SystemTime) -> u64 {
        time.duration_since(std::time::UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_micros()).unwrap_or(0))
            .unwrap_or(0)
    }

    /// A project's folder as `open_project` leaves it: the base, an inserted picture.
    fn unpacked(projects: &Path, name: &str) -> PathBuf {
        let dir = projects.join(name);
        std::fs::create_dir_all(dir.join("assets")).expect("assets");
        std::fs::write(dir.join("base.png"), b"base").expect("base");
        std::fs::write(dir.join("assets").join("logo.png"), b"logo").expect("logo");
        dir
    }

    /// Projects unpacked to be opened are cleared once a week old and held by nothing.
    #[test]
    fn an_unpacked_project_goes_after_a_week_unless_a_window_holds_something_in_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, _spool) = store(&temp);
        let projects = temp.path().join("projects");
        let free = unpacked(&projects, "free-0123456789abcdef");
        let edited = unpacked(&projects, "edited-0123456789abcdef");
        let carded = unpacked(&projects, "carded-0123456789abcdef");
        let pasted = unpacked(&projects, "pasted-0123456789abcdef");
        let touched = unpacked(&projects, "touched-0123456789abcdef");
        let not_one = unpacked(&projects, "not-one-of-them");
        // The names that are swept are the ones a project is unpacked to.
        let name = octosnap_scene::project::unpack_name(Path::new("/nowhere/work.octosnap"));
        assert!(is_unpacked(std::ffi::OsStr::new(&name)), "{name}");
        let now = epoch_us(std::time::SystemTime::now());
        let day = 24 * 3600 * 1_000_000;
        // Something written into one since: its newest file is what dates it.
        let written = std::time::SystemTime::now() + std::time::Duration::from_secs(5 * 24 * 3600);
        std::fs::File::options()
            .write(true)
            .open(touched.join("assets").join("logo.png"))
            .and_then(|file| file.set_modified(written))
            .expect("dated");
        let held: HashSet<PathBuf> = [
            edited.join("base.png"),
            carded.join("base-annotated.png"),
            pasted.join("assets").join("logo.png"),
        ]
        .into_iter()
        .collect();

        assert_eq!(history.sweep_projects(&held, now + 6 * day), 0, "not a week yet");
        assert_eq!(history.sweep_projects(&held, now + 8 * day), 1);
        assert!(!free.exists(), "gone from its name at once");
        for kept in [&edited, &carded, &pasted, &touched, &not_one] {
            assert!(kept.join("base.png").is_file(), "{}", kept.display());
        }
        assert!(emptied(&projects), "and removed behind it");
        assert!(!temp.path().join(RETIRED).exists(), "it never leaves the private folder");

        // Opened again, it is unpacked into the same name.
        unpacked(&projects, "free-0123456789abcdef");
        assert!(free.join("base.png").is_file());
        assert_eq!(history.sweep_projects(&HashSet::new(), now + 30 * day), 5);
        assert!(not_one.join("base.png").is_file(), "not a name a project is unpacked to");
    }

    /// Nothing outside the cache is removed, whatever links are in the way.
    #[test]
    fn clearing_unpacked_projects_never_follows_a_link() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, _spool) = store(&temp);
        let documents = temp.path().join("Documents");
        let theirs = unpacked(&documents, "theirs-0123456789abcdef");
        let projects = temp.path().join("projects");
        std::fs::create_dir_all(&projects).expect("projects");
        // A link with a project folder's name, and links inside a folder that does go.
        symlink(&theirs, projects.join("linked-0123456789abcdef")).expect("link");
        let ours = unpacked(&projects, "ours-0123456789abcdef");
        symlink(&theirs, ours.join("a-directory")).expect("link");
        symlink(theirs.join("base.png"), ours.join("a-file")).expect("link");
        let later = epoch_us(std::time::SystemTime::now()) + 2 * UNPACKED_KEPT_US;

        assert_eq!(history.sweep_projects(&HashSet::new(), later), 1);
        assert!(!ours.exists());
        assert!(emptied(&projects));
        assert!(projects.join("linked-0123456789abcdef").symlink_metadata().is_ok());
        assert!(theirs.join("base.png").is_file());
        assert!(theirs.join("assets").join("logo.png").is_file());

        // And the folder of projects itself turned into a link: nothing behind it goes.
        std::fs::remove_dir_all(&projects).expect("cleared");
        symlink(&documents, &projects).expect("link");
        assert_eq!(history.sweep_projects(&HashSet::new(), later), 0);
        assert!(theirs.join("base.png").is_file());
    }

    /// The bins are emptied at a start and filled by a removal, neither through a link.
    #[test]
    fn a_bin_that_is_a_link_is_neither_emptied_nor_filled() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().expect("tempdir");
        let (root, spool) = (temp.path().join("history"), temp.path().join("spool"));
        let projects = temp.path().join("projects");
        let documents = temp.path().join("Documents");
        let theirs = unpacked(&documents, "thesis");
        for base in [&root, &spool, &projects] {
            std::fs::create_dir_all(base).expect("base");
            symlink(&documents, base.join(RETIRED)).expect("link");
        }
        let open = || History::open(root.clone(), spool.clone(), Retention::Week, true);
        let history = open();
        assert!(theirs.join("base.png").is_file());

        // What would have waited there is removed where it is.
        let reel = spool.join("01Z.reel");
        crate::recording::render::tests::write_reel(&reel, 2);
        discard_reel(&reel, &spool);
        assert!(!reel.exists());
        let ours = unpacked(&projects, "ours-0123456789abcdef");
        let later = epoch_us(std::time::SystemTime::now()) + 2 * UNPACKED_KEPT_US;
        assert_eq!(history.sweep_projects(&HashSet::new(), later), 0);
        assert!(ours.join("base.png").is_file(), "left, not moved behind the link");
        assert_eq!(std::fs::read_dir(&documents).expect("documents").count(), 1);

        // And the folder of projects turned into a link to one that has a bin of its own.
        std::fs::remove_dir_all(&projects).expect("cleared");
        let elsewhere = temp.path().join("Elsewhere");
        let kept = unpacked(&elsewhere.join(RETIRED), "kept");
        symlink(&elsewhere, &projects).expect("link");
        open();
        // Nothing was handed to the worker, so there is nothing to wait for but time.
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(kept.join("base.png").is_file());
        assert!(theirs.join("base.png").is_file());
    }

    #[test]
    fn keep_saved_off_means_a_saved_capture_is_not_filed() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, _spool) = store(&temp);
        assert!(history.files(true));
        history.set_policy(Retention::Week, false);
        assert!(!history.files(true));
        assert!(history.files(false));
    }

    #[test]
    fn last_filed_is_the_card_that_closed_last_not_the_newest_capture() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let mut newest_capture = capture(&spool, "01J");
        newest_capture.timestamp = 100;
        let mut oldest_capture = capture(&spool, "01I");
        oldest_capture.timestamp = 1;
        history.file(&newest_capture, None, None, false).expect("filed");
        std::thread::sleep(std::time::Duration::from_millis(2));
        history.file(&oldest_capture, None, None, false).expect("filed");
        assert_eq!(history.last_filed().map(|e| e.id), Some("01I".to_owned()));
        assert_eq!(history.entries()[0].id, "01J", "the strip still sorts by capture time");
    }

    #[test]
    fn a_deleted_entry_takes_its_kept_spool_copy_with_it_unless_a_window_holds_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let gone = capture(&spool, "01K");
        let held = capture(&spool, "01L");
        history.file(&gone, None, None, true).expect("filed");
        history.file(&held, None, None, true).expect("filed");
        let open: HashSet<PathBuf> = [held.path.clone()].into_iter().collect();
        *history.open.borrow_mut() = Some(Rc::new({
            let open = open.clone();
            move || open.clone()
        }));

        assert!(history.remove("01K"));
        assert!(!gone.path.exists(), "the copy Copy or Annotate left is gone too");
        assert!(!gone.meta_path.exists());
        // Nothing for the janitor to file again: the capture stays deleted.
        assert_eq!(history.sweep_spool(&open, u64::MAX).0, 0);
        assert!(history.get("01K").is_none());

        assert_eq!(history.clear(), 1);
        assert!(held.path.is_file(), "an editor still has it open");
        assert!(held.meta_path.is_file());
    }

    #[test]
    fn filing_again_with_nothing_to_file_keeps_the_entry_that_has_the_files() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let capture = capture(&spool, "01M");
        let entry = history.file(&capture, None, None, false).expect("filed");
        assert!(!capture.path.exists());
        // A second card for the same capture closes: its spool copy went with the first.
        assert!(history.file(&capture, None, None, false).is_none());
        assert!(entry.path.is_file(), "the filed copy is still there");
        assert_eq!(history.get("01M").map(|e| e.path), Some(entry.path.clone()));

        // An entry whose file is gone anyway is dropped by a restore, not kept for ever.
        std::fs::remove_file(&entry.path).expect("lose the file");
        assert!(history.take("01M").is_none());
        assert!(history.get("01M").is_none());
        assert!(history.last_filed().is_none());
    }

    #[test]
    fn nothing_outside_the_apps_own_directories_is_deleted() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let elsewhere = temp.path().join("Documents");
        std::fs::create_dir_all(&elsewhere).expect("documents");

        // A capture whose paths name the user's files, as a D-Bus caller can send.
        let mut foreign = capture(&elsewhere, "thesis");
        foreign.meta_path = elsewhere.join("id_ed25519");
        std::fs::write(&foreign.meta_path, b"key").expect("key");
        history.file(&foreign, None, None, false).expect("filed");
        assert!(foreign.path.is_file(), "the user's file stays");
        assert!(foreign.meta_path.is_file());

        // A `..` back out of the spool is not inside it either.
        let sneaky = spool.join("..").join("Documents").join("thesis.png");
        assert!(!history.owns(&sneaky));
        assert!(history.owns(&spool.join("01N.png")));
        let projects = temp.path().join("projects").join("work");
        std::fs::create_dir_all(&projects).expect("projects");
        assert!(history.owns(&projects.join("base.png")));
        assert!(!history.owns(&spool));

        // A record that puts its files elsewhere does not get that directory removed:
        // the entry's directory is the root's, by id.
        let mut record = history.get("thesis").expect("entry");
        record.path = elsewhere.join("thesis.png");
        write_json(&temp.path().join("history/thesis").join(ENTRY_FILE), &record);
        let history =
            History::open(temp.path().join("history"), spool.clone(), Retention::Week, true);
        assert!(history.remove("thesis"));
        assert!(elsewhere.join("thesis.png").is_file());
        assert!(!temp.path().join("history/thesis").exists());

        // Nor can an id read from a record name the root or anything above it.
        record.id = "..".to_owned();
        let dir = temp.path().join("history/dotdot");
        std::fs::create_dir_all(&dir).expect("dir");
        write_json(&dir.join(ENTRY_FILE), &record);
        let history = History::open(temp.path().join("history"), spool, Retention::Week, true);
        assert!(history.remove(".."));
        assert!(temp.path().join("history").is_dir());
        assert!(elsewhere.join("thesis.png").is_file());
    }

    /// A capture not read yet is looked for once: the reader's tick and every search
    /// after that remember the miss, until its text is written.
    #[test]
    fn a_text_not_read_is_looked_for_once() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let entry = history.file(&capture(&spool, "01T"), None, None, false).expect("filed");
        assert!(history.text_of(&entry).is_none());
        assert_eq!(history.unread().len(), 1);

        // Written behind the store's back, it is not seen: the miss is remembered.
        let file = entry.dir().expect("dir").join(octosnap_core::search::TEXT_FILE);
        std::fs::write(&file, "behind its back").expect("text");
        assert!(history.text_of(&entry).is_none());

        // Written through the store, it is.
        assert!(history.set_text("01T", "invoice 42"));
        assert_eq!(history.text_of(&entry).as_deref(), Some("invoice 42"));
        assert!(history.unread().is_empty());
        assert_eq!(history.search(&["invoice".to_owned()]).len(), 1);
    }

    /// The reader only asks whether a capture has been read, so it opens no text and keeps
    /// none; a search does both.
    #[test]
    fn only_a_search_loads_the_texts() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        history.file(&capture(&spool, "01T"), None, None, false).expect("filed");
        assert!(history.set_text("01T", "invoice 42"));
        history.file(&capture(&spool, "02T"), None, None, false).expect("filed");
        // As the app finds them at its next start.
        let history = History::open(temp.path().join("history"), spool, Retention::Week, true);

        let unread: Vec<String> = history.unread().into_iter().map(|entry| entry.id).collect();
        assert_eq!(unread, ["02T"]);
        assert_eq!(history.texts.kept(), 0);

        assert_eq!(history.search(&["invoice".to_owned()]).len(), 1);
        assert_eq!(history.texts.kept(), 1);
        // A text read while they are kept is found by the next search.
        assert!(history.set_text("02T", "invoice 43"));
        assert_eq!(history.search(&["invoice".to_owned()]).len(), 2);

        assert!(history.unread().is_empty());
        assert_eq!(history.forget_texts(), 2);
        assert_eq!(history.texts.kept(), 0);
        assert_eq!(history.unread().len(), 2);
        assert!(history.search(&["invoice".to_owned()]).is_empty());
    }

    /// The strip reads the texts on a worker as it opens. One deleted while it did is not
    /// brought back.
    #[test]
    fn the_texts_are_read_ahead_and_a_deleted_one_stays_deleted() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        history.file(&capture(&spool, "01T"), None, None, false).expect("filed");
        assert!(history.set_text("01T", "Invoice 42"));
        let context = glib::MainContext::new();

        context.block_on(Rc::clone(&history).read_texts_ahead());
        assert_eq!(history.texts.kept(), 1);
        assert_eq!(history.search(&["invoice".to_owned()]).len(), 1);

        assert!(history.set_text("01T", "Invoice 43"));
        assert_eq!(history.texts.kept(), 0);
        let mut ahead = std::pin::pin!(Rc::clone(&history).read_texts_ahead());
        // Begun, and then the text goes. Its file stays here, so that the worker always has
        // something to read, and only what it read being out of date keeps it out.
        context.block_on(std::future::poll_fn(|cx| {
            let _ = ahead.as_mut().poll(cx);
            std::task::Poll::Ready(())
        }));
        history.texts.forget("01T");
        context.block_on(ahead);
        assert_eq!(history.texts.kept(), 0);
    }

    /// A search keeps its texts lower-cased; what a result quotes is the text as it was
    /// read, whether or not a search has been through it.
    #[test]
    fn a_search_ignores_case_and_the_text_keeps_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (history, spool) = store(&temp);
        let entry = history.file(&capture(&spool, "01T"), None, None, false).expect("filed");
        assert!(history.set_text("01T", "Facture \u{c9}T\u{c9} 42"));
        let terms = octosnap_core::search::terms("\u{e9}t\u{e9} FACTURE");
        assert_eq!(history.search(&terms).len(), 1);
        assert_eq!(history.text_of(&entry).as_deref(), Some("Facture \u{c9}T\u{c9} 42"));
        assert_eq!(history.search(&terms).len(), 1, "and again, from what is kept");
    }

    /// The history and the spool are the owner's alone, whatever mode they were made with.
    #[test]
    fn the_capture_directories_are_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = tempfile::tempdir().expect("tempdir");
        let spool = temp.path().join("spool");
        std::fs::create_dir_all(&spool).expect("spool");
        std::fs::set_permissions(&spool, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let root = temp.path().join("history");
        let _history = History::open(root.clone(), spool.clone(), Retention::Week, true);
        let mode = |dir: &Path| std::fs::metadata(dir).expect("dir").permissions().mode() & 0o777;
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&spool), 0o700);
    }
}
