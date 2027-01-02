// SPDX-License-Identifier: GPL-3.0-or-later

//! The history's text, and finding captures by it (`HIS-05`, `SYS-13`, D181).
//!
//! What the device read in a capture is kept beside it, as `text.txt` in its directory, so
//! it goes wherever the entry goes: a delete, a restore or the retention janitor removes
//! the directory and the text with it. The strip's search and the Activities search ask
//! [`History::search`], which reads each file once and keeps it, lower-cased. The reader wants
//! to know only which captures have no text yet, and that takes no reading: until D216 it
//! loaded every text at start.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::rc::Rc;

use gtk::gio;
use octosnap_core::history::Entry;
use octosnap_core::search::{self, TEXT_FILE};
use tracing::{debug, info, warn};

use super::History;

/// What is known of the captures' texts, by the captures' ids.
#[derive(Debug, Default)]
pub(super) struct Texts {
    /// Whether a capture has been read, for each one asked about. A miss is kept as well, so
    /// the reader and every search do not look for its missing file again: the history is
    /// the only writer, and writing a text, filing the capture again or forgetting it
    /// clears this.
    read: RefCell<HashMap<String, bool>>,
    /// The texts, lower-cased as a search looks through them, once one has or the strip has
    /// opened. Only that copy: the few results that quote a line read their file again.
    kept: RefCell<HashMap<String, Rc<str>>>,
    /// Raised by every text that changes or goes, so that one a worker was reading
    /// meanwhile is not kept.
    changes: Cell<u64>,
}

impl Texts {
    /// A capture that is gone, or has been filed again.
    pub(super) fn forget(&self, id: &str) {
        self.changes.set(self.changes.get() + 1);
        self.read.borrow_mut().remove(id);
        self.kept.borrow_mut().remove(id);
    }

    fn forget_all(&self) {
        self.changes.set(self.changes.get() + 1);
        self.read.borrow_mut().clear();
        self.kept.borrow_mut().clear();
    }

    /// The texts in memory.
    #[cfg(test)]
    pub(super) fn kept(&self) -> usize {
        self.kept.borrow().len()
    }
}

/// A capture not read yet, as the reader wants to know it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unread {
    pub id: String,
    pub filed_at: u64,
}

impl History {
    /// What was read in a capture, as it was read: `None` while it has not been read, and
    /// an empty text for one that was read and holds none.
    #[must_use]
    pub fn text_of(&self, entry: &Entry) -> Option<String> {
        if !self.is_read(entry) {
            return None;
        }
        let Ok(text) = std::fs::read_to_string(entry.dir()?.join(TEXT_FILE)) else {
            // Gone, or not text: it is read again.
            self.texts.read.borrow_mut().insert(entry.id.clone(), false);
            return None;
        };
        Some(text)
    }

    /// [`Self::text_of`] lower-cased, for a search: read and lower-cased once, and kept.
    fn lowered_text(&self, entry: &Entry) -> Option<Rc<str>> {
        if let Some(kept) = self.texts.kept.borrow().get(&entry.id) {
            return Some(Rc::clone(kept));
        }
        let text: Rc<str> = self.text_of(entry)?.to_lowercase().into();
        self.texts.kept.borrow_mut().insert(entry.id.clone(), Rc::clone(&text));
        Some(text)
    }

    /// Whether a capture has been read, from its file being there.
    fn is_read(&self, entry: &Entry) -> bool {
        if let Some(known) = self.texts.read.borrow().get(&entry.id) {
            return *known;
        }
        let read = entry.dir().is_some_and(|dir| dir.join(TEXT_FILE).is_file());
        self.texts.read.borrow_mut().insert(entry.id.clone(), read);
        read
    }

    /// Keeps what was read in a capture, if it is still in the history. Written beside the
    /// capture through a temporary file, so a search never reads half a text, and never
    /// into a directory that is gone: the capture may have been restored or deleted while
    /// it was being read.
    pub fn set_text(&self, id: &str, text: &str) -> bool {
        let Some(entry) = self.get(id) else { return false };
        let Some(dir) = entry.dir() else { return false };
        if !dir.is_dir() {
            return false;
        }
        let file = dir.join(TEXT_FILE);
        let partial = dir.join(format!("{TEXT_FILE}.partial"));
        let written = std::fs::File::create(&partial)
            .and_then(|mut out| out.write_all(text.as_bytes()))
            .and_then(|()| std::fs::rename(&partial, &file));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&partial);
            debug!(id, "the text read was not kept: {e}");
            return false;
        }
        self.texts.forget(id);
        self.texts.read.borrow_mut().insert(id.to_owned(), true);
        true
    }

    /// Settings turned reading off: every text read so far is deleted.
    pub fn forget_texts(&self) -> usize {
        let mut removed = 0;
        for entry in self.entries.borrow().iter() {
            let Some(dir) = entry.dir() else { continue };
            match std::fs::remove_file(dir.join(TEXT_FILE)) {
                Ok(()) => removed += 1,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => warn!(id = entry.id, "could not delete the text read: {e}"),
            }
        }
        self.texts.forget_all();
        info!(removed, "the history's texts deleted");
        removed
    }

    /// The captures every term finds, newest first: in their text, their app or their
    /// window's title (`octosnap_core::search`).
    #[must_use]
    pub fn search(&self, terms: &[String]) -> Vec<Entry> {
        // Borrowed, and only what matches is copied out.
        self.entries
            .borrow()
            .iter()
            .filter(|entry| {
                let text = self.lowered_text(entry);
                search::matches_lowered(terms, entry, text.as_deref().unwrap_or_default())
            })
            .cloned()
            .collect()
    }

    /// Reads on a worker the texts no search has read yet, for the strip as it opens: the
    /// first letter typed into it then waits for none of a thousand small files.
    pub async fn read_texts_ahead(self: Rc<Self>) {
        let unread: Vec<(String, PathBuf)> = {
            let kept = self.texts.kept.borrow();
            let entries = self.entries.borrow();
            let unread = entries.iter().filter(|e| !kept.contains_key(&e.id) && self.is_read(e));
            unread.filter_map(|e| Some((e.id.clone(), e.dir()?.join(TEXT_FILE)))).collect()
        };
        if unread.is_empty() {
            return;
        }
        let changes = self.texts.changes.get();
        let read = gio::spawn_blocking(move || {
            let lowered = |file| Some(std::fs::read_to_string(file).ok()?.to_lowercase());
            unread.into_iter().filter_map(|(id, file)| Some((id, lowered(file)?))).collect()
        });
        let Ok(read): Result<Vec<(String, String)>, _> = read.await else { return };
        // What was read may be a text that has been deleted since. A search reads those left.
        if self.texts.changes.get() == changes {
            self.texts.kept.borrow_mut().extend(read.into_iter().map(|(id, t)| (id, t.into())));
        }
    }

    /// The captures not read yet, newest first, of the kinds that are a still picture.
    #[must_use]
    pub fn unread(&self) -> Vec<Unread> {
        self.entries
            .borrow()
            .iter()
            .filter(|entry| readable(entry) && !self.is_read(entry))
            .map(|entry| Unread { id: entry.id.clone(), filed_at: entry.filed_at })
            .collect()
    }
}

/// Whether an entry is a picture the device can read: a recording is not, and a GIF's
/// frames are what its first frame shows, which its title says better.
fn readable(entry: &Entry) -> bool {
    use octosnap_core::history::Kind;
    matches!(
        entry.kind,
        Kind::Screenshot | Kind::Scrolling | Kind::Ocr | Kind::External | Kind::Project
    ) && !octosnap_core::history::is_gif(&entry.path)
}
