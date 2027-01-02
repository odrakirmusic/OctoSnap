// SPDX-License-Identifier: GPL-3.0-or-later

//! `HIS-05` (D181): every capture in the history is read on the device, so the history and
//! the Activities search find it by what it says.
//!
//! One capture at a time, on the text capture's own worker, and at most one every few
//! seconds. A capture filed while the app runs is read a few seconds after it is filed:
//! one read is two or three seconds of one core, and a search for the screenshot just taken
//! should find it. The ones from before -- the history a first run finds, or what was filed
//! while reading was off -- wait until GNOME says the session is idle
//! (`org.gnome.SessionManager.Presence`, whose status the screen's dimming follows), and
//! not in power-saver mode. With no session manager to ask, they wait.
//!
//! It looks when something has happened, and once more after each read (D212): a capture was
//! filed, a language pack was installed, Settings turned reading on, the session went idle,
//! power saver went off. In between there is no timer. Until then it looked every five
//! seconds for as long as the session lasted, and those were all the times an idle service
//! woke up.
//!
//! Nothing is read without a language pack or with Settings' switch off, and a capture
//! that could not be read is not tried again until the next start.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use octosnap_core::history::Entry;
use tracing::{debug, info};

use super::History;
use super::search::Unread;

/// How long after something has happened the reader looks, and between two reads: one
/// capture every five seconds at most.
const EVERY_S: u32 = 5;
/// How long after it is filed a capture is read: its card has just closed, and its
/// thumbnail is still being made.
const FRESH_AFTER_US: u64 = 4 * 1_000_000;
/// The largest picture read, in pixels. A scrolling capture of a long page can be tens of
/// megapixels, which is hundreds of megabytes to hold for a read.
const LARGEST: u64 = 40_000_000;
/// `org.gnome.SessionManager.Presence`'s status while the session is idle.
const PRESENCE_IDLE: u32 = 3;

/// What the reader does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Next {
    /// Read this capture now: it was filed while the app runs.
    Now(String),
    /// Read this capture once the session is idle.
    WhenIdle(String),
    Nothing,
}

/// The next capture to read, of those not read yet, newest first. One filed since
/// `started_us`, and long enough ago, is read now; the newest of the rest waits for the
/// session to be idle. `failed` are left out.
pub(crate) fn next(
    unread: &[Unread],
    failed: &HashSet<String>,
    started_us: u64,
    now_us: u64,
) -> Next {
    let mut later = None;
    for entry in unread.iter().filter(|entry| !failed.contains(&entry.id)) {
        if entry.filed_at >= started_us {
            if now_us.saturating_sub(entry.filed_at) >= FRESH_AFTER_US {
                return Next::Now(entry.id.clone());
            }
            continue;
        }
        if later.is_none() {
            later = Some(entry.id.clone());
        }
    }
    later.map_or(Next::Nothing, Next::WhenIdle)
}

/// How many seconds until a capture filed while the app runs has waited its
/// [`FRESH_AFTER_US`], the first of them, when one is still waiting. Nothing else will say
/// that it has.
fn due(unread: &[Unread], failed: &HashSet<String>, started_us: u64, now_us: u64) -> Option<u32> {
    unread
        .iter()
        .filter(|entry| entry.filed_at >= started_us && !failed.contains(&entry.id))
        .map(|entry| FRESH_AFTER_US.saturating_sub(now_us.saturating_sub(entry.filed_at)))
        .min()
        .map(|us| u32::try_from(us.div_ceil(1_000_000)).unwrap_or(EVERY_S).max(1))
}

/// The reader, for as long as the app runs.
pub struct Reader {
    history: Weak<History>,
    settings: crate::settings::Settings,
    started_us: u64,
    reading: Cell<bool>,
    failed: RefCell<HashSet<String>>,
    presence: RefCell<Option<gio::DBusProxy>>,
    /// The next look, when there is to be one.
    timer: RefCell<Option<glib::SourceId>>,
    /// Asked for once a read has waited for power saver to go off, and kept for its signal.
    power: RefCell<Option<gio::PowerProfileMonitor>>,
    /// Why the last look read nothing, so the log says it once rather than every tick.
    waiting: Cell<&'static str>,
}

impl std::fmt::Debug for Reader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reader")
            .field("reading", &self.reading.get())
            .field("failed", &self.failed.borrow().len())
            .finish_non_exhaustive()
    }
}

thread_local! {
    /// The app's one reader, held for as long as it runs.
    static READER: RefCell<Option<Rc<Reader>>> = const { RefCell::new(None) };
}

/// Starts reading the history's captures, and keeps on for the life of the app.
pub fn start(history: &Rc<History>, settings: crate::settings::Settings) {
    let reader = Rc::new(Reader {
        history: Rc::downgrade(history),
        settings: settings.clone(),
        started_us: glib::real_time().unsigned_abs(),
        reading: Cell::new(false),
        failed: RefCell::new(HashSet::new()),
        presence: RefCell::new(None),
        timer: RefCell::new(None),
        power: RefCell::new(None),
        waiting: Cell::new(""),
    });
    {
        let weak = Rc::downgrade(&reader);
        glib::spawn_future_local(async move {
            let proxy = gio::DBusProxy::for_bus_future(
                gio::BusType::Session,
                gio::DBusProxyFlags::DO_NOT_AUTO_START,
                None,
                "org.gnome.SessionManager",
                "/org/gnome/SessionManager/Presence",
                "org.gnome.SessionManager.Presence",
            )
            .await;
            let Some(reader) = weak.upgrade() else { return };
            match proxy {
                Ok(proxy) if proxy.name_owner().is_some() => {
                    // The property the look reads, so by then it says what the signal did.
                    proxy.connect_local("g-properties-changed", false, move |_| {
                        if let Some(reader) = weak.upgrade().filter(|reader| reader.idle()) {
                            reader.look_soon(EVERY_S);
                        }
                        None
                    });
                    *reader.presence.borrow_mut() = Some(proxy);
                    // Idle since before anybody was listening, and no signal to come.
                    if reader.idle() {
                        reader.look_soon(EVERY_S);
                    }
                }
                Ok(_) => debug!("no session manager: captures from before wait"),
                Err(e) => debug!("no session manager ({e}): captures from before wait"),
            }
        });
    }
    {
        let weak = Rc::downgrade(&reader);
        history.connect_changed(move || {
            let reader = weak.upgrade();
            if let Some(reader) = &reader {
                reader.look_soon(EVERY_S);
            }
            reader.is_some()
        });
    }
    {
        let weak = Rc::downgrade(&reader);
        settings.connect_keys_changed(&["history-read-text"], move || {
            if let Some(reader) = weak.upgrade() {
                reader.look_soon(EVERY_S);
            }
        });
    }
    reader.look_soon(EVERY_S);
    READER.set(Some(reader));
}

/// A language pack was installed or removed: there may be something to read with now.
pub fn packs_changed() {
    READER.with_borrow(|reader| {
        if let Some(reader) = reader {
            reader.look_soon(EVERY_S);
        }
    });
}

impl Reader {
    /// Looks once, `seconds` from now, unless a look is already on its way. A read under way
    /// is followed by one of its own.
    fn look_soon(self: &Rc<Self>, seconds: u32) {
        if self.reading.get() || self.timer.borrow().is_some() {
            return;
        }
        let weak = Rc::downgrade(self);
        let timer = glib::timeout_add_seconds_local_once(seconds, move || {
            if let Some(reader) = weak.upgrade() {
                reader.timer.take();
                reader.look();
            }
        });
        self.timer.replace(Some(timer));
    }

    /// Reads the next capture there is, or leaves it to what will bring one: every way out
    /// of here without a read is ended by a signal [`start`] listens to, or by a timer.
    fn look(self: &Rc<Self>) {
        if self.reading.get() {
            return;
        }
        let Some(history) = self.history.upgrade() else { return };
        if !self.settings.history_read_text() {
            self.wait("reading is off in Settings");
            return;
        }
        if !crate::ocr::ready() {
            self.wait("no language pack");
            return;
        }
        let now = glib::real_time().unsigned_abs();
        let unread = history.unread();
        let next = next(&unread, &self.failed.borrow(), self.started_us, now);
        if let Some(entry) = self.wanted(next).and_then(|id| history.get(&id)) {
            self.waiting.set("");
            self.read(entry);
        } else if let Some(seconds) = due(&unread, &self.failed.borrow(), self.started_us, now) {
            self.look_soon(seconds);
        }
    }

    /// The capture to read now, if there is one and it need not wait.
    fn wanted(self: &Rc<Self>, next: Next) -> Option<String> {
        match next {
            Next::Now(id) => Some(id),
            Next::Nothing => {
                self.wait("everything is read");
                None
            }
            Next::WhenIdle(_) if !self.idle() => {
                self.wait("the session is not idle");
                None
            }
            Next::WhenIdle(_) if self.saving_power() => {
                self.wait("power saver is on");
                None
            }
            Next::WhenIdle(id) => Some(id),
        }
    }

    /// Whether power saver is on. When it is, the reader hears of it going off.
    fn saving_power(self: &Rc<Self>) -> bool {
        let monitor = gio::PowerProfileMonitor::get_default();
        let saving = monitor.is_power_saver_enabled();
        if saving && self.power.borrow().is_none() {
            let weak = Rc::downgrade(self);
            monitor.connect_power_saver_enabled_notify(move |_| {
                if let Some(reader) = weak.upgrade() {
                    reader.look_soon(EVERY_S);
                }
            });
            self.power.replace(Some(monitor));
        }
        saving
    }

    /// Says once why nothing is being read.
    fn wait(&self, why: &'static str) {
        if self.waiting.replace(why) != why {
            debug!(why, "the history reader waits");
        }
    }

    /// Whether GNOME says the session is idle.
    fn idle(&self) -> bool {
        self.presence
            .borrow()
            .as_ref()
            .and_then(|proxy| proxy.cached_property("status"))
            .and_then(|status| status.get::<u32>())
            .is_some_and(|status| status == PRESENCE_IDLE)
    }

    fn read(self: &Rc<Self>, entry: Entry) {
        self.reading.set(true);
        let script = crate::settings::ocr_config().script;
        let started = std::time::Instant::now();
        let id = entry.id.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let path = entry.path.clone();
            let size = u64::from(entry.width) * u64::from(entry.height);
            let pixels = if size > LARGEST {
                Err(format!("{}x{} is more than the reader reads", entry.width, entry.height))
            } else {
                gio::spawn_blocking(move || rgba_of(&path))
                    .await
                    .unwrap_or_else(|_| Err("the decoder stopped".to_owned()))
            };
            let read = match pixels {
                Ok((width, height, rgba)) => {
                    crate::ocr::words_in_background(width, height, rgba, script).await
                }
                Err(why) => Err(why),
            };
            let Some(reader) = weak.upgrade() else { return };
            reader.reading.set(false);
            // The next one, if there is a next one.
            reader.look_soon(EVERY_S);
            let ms = started.elapsed().as_millis();
            let Some(history) = reader.history.upgrade() else { return };
            // Turned off while this one was being read: every other text has been deleted
            // (`History::forget_texts`), and this one would stay and be found. Not a
            // failure, so it is read again once reading is on.
            if !reader.settings.history_read_text() {
                info!(id, ms, "history read dropped: reading is off in Settings");
                return;
            }
            match read {
                Ok(words) => {
                    let page = octosnap_ocr::live::Page::new(&words);
                    let text = page
                        .all()
                        .map(|(a, b)| page.text(a, b, octosnap_ocr::Breaks::Keep))
                        .unwrap_or_default();
                    let kept = history.set_text(&id, &text);
                    // Read by `history-test.sh`: how much, never what.
                    info!(id, chars = text.chars().count(), kept, ms, "history read");
                }
                Err(why) => {
                    info!(id, why, ms, "history read failed");
                    reader.failed.borrow_mut().insert(id);
                }
            }
        });
    }
}

/// A capture as straight RGBA rows: a PNG through the decoder the thumbnails use, anything
/// else -- a file opened with the app -- through GDK's loaders.
pub(crate) fn rgba_of(path: &std::path::Path) -> Result<(usize, usize, Vec<u8>), String> {
    if let Ok((rgba, width, height)) = super::thumbnail::decode_png(path) {
        return Ok((width, height, rgba));
    }
    let texture = gdk::Texture::from_filename(path).map_err(|e| e.to_string())?;
    let width = usize::try_from(texture.width()).map_err(|e| e.to_string())?;
    let height = usize::try_from(texture.height()).map_err(|e| e.to_string())?;
    let mut downloader = gdk::TextureDownloader::new(&texture);
    downloader.set_format(gdk::MemoryFormat::R8g8b8a8);
    let (bytes, stride) = downloader.download_bytes();
    let mut rgba = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        let from = y * stride;
        rgba.extend_from_slice(bytes.get(from..from + width * 4).ok_or("short rows")?);
    }
    Ok((width, height, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1_000_000;

    fn entry(id: &str, filed_at: u64) -> Unread {
        Unread { id: id.to_owned(), filed_at }
    }

    #[test]
    fn a_capture_filed_while_the_app_runs_is_read_a_few_seconds_later() {
        let started = 10_000 * S;
        let unread = [entry("new", started + 10 * S), entry("old", started - 3600 * S)];
        let none = HashSet::new();
        // Two seconds after it was filed: too soon, and the old one waits for idle.
        assert_eq!(next(&unread, &none, started, started + 12 * S), Next::WhenIdle("old".into()));
        // Five seconds after: now.
        assert_eq!(next(&unread, &none, started, started + 15 * S), Next::Now("new".into()));
    }

    #[test]
    fn the_captures_from_before_wait_for_idle_newest_first() {
        let started = 10_000 * S;
        let unread = [entry("b", started - 10 * S), entry("a", started - 20 * S)];
        assert_eq!(next(&unread, &HashSet::new(), started, started), Next::WhenIdle("b".into()));
    }

    #[test]
    fn a_capture_that_failed_is_not_tried_again() {
        let started = 10_000 * S;
        let unread = [entry("bad", started + S), entry("old", started - S)];
        let failed: HashSet<String> = ["bad".to_owned()].into();
        assert_eq!(next(&unread, &failed, started, started + 60 * S), Next::WhenIdle("old".into()));
        let failed: HashSet<String> = ["bad".to_owned(), "old".to_owned()].into();
        assert_eq!(next(&unread, &failed, started, started + 60 * S), Next::Nothing);
    }

    /// A capture found too soon after it was filed has a look of its own coming, because
    /// nothing else would tell the reader that its four seconds are over.
    #[test]
    fn a_capture_filed_a_moment_ago_is_looked_at_again_when_it_is_due() {
        let started = 10_000 * S;
        let none = HashSet::new();
        let filed = started + 10 * S;
        let unread = [entry("new", filed), entry("old", started - S)];
        assert_eq!(due(&unread, &none, started, filed + S), Some(3));
        assert_eq!(due(&unread, &none, started, filed + S + 1), Some(3));
        // Not at once, however little is left.
        assert_eq!(due(&unread, &none, started, filed + 4 * S - 1), Some(1));
        // The first of several.
        let two = [entry("newer", filed + 2 * S), entry("new", filed)];
        assert_eq!(due(&two, &none, started, filed + 3 * S), Some(1));
        // The ones from before wait for a signal, and one that failed for the next start.
        assert_eq!(due(&unread[1..], &none, started, filed), None);
        let failed: HashSet<String> = ["new".to_owned()].into();
        assert_eq!(due(&unread, &failed, started, filed), None);
    }
}
