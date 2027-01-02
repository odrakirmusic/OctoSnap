// SPDX-License-Identifier: GPL-3.0-or-later

//! What the app has freed, given back to the kernel once it has fallen idle (D221).
//!
//! glibc keeps freed memory for the next allocation, and the app runs until the session ends.
//! After Settings, the editor or a text read it went on holding 6 to 12 MB of pages that
//! nothing used. So [`later`] is called at every end that can leave the app with nothing to
//! do, and if nothing else has ended [`AFTER_S`] later, and nothing is open, the free pages
//! go back (`octosnap_sys::give_back`).
//!
//! Each end starts a timer of its own that fires once, and a later end makes the ones before
//! it stale: nothing looks on a schedule. A stale timer is not cancelled. It wakes the main
//! loop once when its time comes and does nothing, so an app left alone is still woken once
//! for each of its last ends, those of the past [`AFTER_S`], and then not at all. Where
//! something is still open when the time comes, nothing is done: what closes it is another
//! end.

use std::cell::Cell;
use std::time::Instant;

use gtk::prelude::*;
use tracing::debug;

/// How long after the last end. Longer than the history strip keeps its pictures (60 s), so
/// that they are free by then, and long enough that the next of a run of captures finds its
/// memory where it was.
const AFTER_S: u32 = 65;

thread_local! {
    /// [`register`] has run: see [`has_an_app`].
    static WATCHING: Cell<bool> = const { Cell::new(false) };
    /// Counts the ends, so that only the last one's wait gives anything back.
    static TURN: Cell<u64> = const { Cell::new(0) };
}

/// Hears of every window that goes: a card, a pin, an editor, the history, a pill, and
/// Settings and the dialogs, which are not the application's windows and which its
/// `window-removed` would not tell of.
pub fn register() {
    WATCHING.set(true);
    gtk::Window::toplevels().connect_items_changed(|_, _, removed, _| {
        if removed > 0 {
            later();
        }
    });
}

/// The app may have fallen idle: gives back what is free some while from now, unless
/// something else ends before that.
pub fn later() {
    let turn = next_turn();
    if !has_an_app() {
        return;
    }
    // No source to cancel: `SourceId::remove` panics on one that has fired (D32), so a later
    // end makes this one's turn stale instead.
    glib::timeout_add_seconds_local_once(AFTER_S, move || {
        if due(turn, open_or_under_way) {
            now();
        }
    });
}

/// Whether there is an app with a main loop to start a timer on. There is none in a test, and
/// two that start one at the same moment fail each other: only one thread at a time can have
/// the default main context.
pub fn has_an_app() -> bool {
    WATCHING.get()
}

fn next_turn() -> u64 {
    let turn = TURN.get() + 1;
    TURN.set(turn);
    turn
}

/// Whether the wait that began at `turn` is the one to give memory back: nothing has ended
/// since it began, no work is under way, and `in_use` names nothing.
fn due(turn: u64, in_use: impl FnOnce() -> Option<&'static str>) -> bool {
    if TURN.get() != turn {
        return false;
    }
    let held = if crate::busy::is_busy() { Some("work") } else { in_use() };
    if let Some(held) = held {
        debug!(held, "freed memory stays until the next end");
    }
    held.is_none()
}

/// What of the app is open or still under way, if anything is. What it holds is in use, and
/// its end calls [`later`] again.
fn open_or_under_way() -> Option<&'static str> {
    [
        ("a window", crate::update::a_window_is_shown()),
        // Hidden ones too, which no window of theirs shows.
        ("a card", crate::overlay().is_some_and(|overlay| overlay.holds_anything())),
        ("a pin", crate::pins().is_some_and(|pins| pins.count() > 0)),
        ("a recording", crate::recorder().is_some_and(|recorder| recorder.is_in_use())),
        ("a scrolling capture", crate::scroller().is_some_and(|scroller| scroller.is_scrolling())),
        ("a GIF being written", !crate::recording::render::rendering().is_empty()),
        ("a text read", crate::ocr::is_reading()),
    ]
    .into_iter()
    .find_map(|(what, held)| held.then_some(what))
}

/// Gives the free pages back, and says how long it took and how much went.
///
/// On the main loop, and not always within the 4 ms that `spec/10` §6 allows there: after
/// Settings, with part of the heap swapped out, it took 5 to 23 ms. Nothing is on the screen
/// then to stutter, but a capture that arrives in that moment waits for it.
fn now() {
    let before = private_kib();
    let started = Instant::now();
    let gave = octosnap_sys::give_back();
    let us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    let kib = before.zip(private_kib()).map_or(0, |(before, after)| before.saturating_sub(after));
    debug!(us, gave, kib, "freed memory given back to the kernel");
}

/// The process's own memory, not a file's, in KiB.
fn private_kib() -> Option<u64> {
    anonymous(&std::fs::read_to_string("/proc/self/status").ok()?)
}

/// `RssAnon` and `VmSwap` of a `/proc/<pid>/status`: a free page that was swapped out is
/// given back too, and a trim reads some pages back in to do its work.
fn anonymous(status: &str) -> Option<u64> {
    let kib = |name: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(name))?;
        line.split_whitespace().next()?.parse::<u64>().ok()
    };
    Some(kib("RssAnon:")? + kib("VmSwap:").unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_end_gives_memory_back() {
        let first = next_turn();
        let second = next_turn();
        assert!(!due(first, || None), "something has ended since");
        assert!(due(second, || None));
    }

    #[test]
    fn work_under_way_or_something_open_puts_it_off() {
        let turn = next_turn();
        assert!(!due(turn, || Some("a card")));
        let work = crate::busy::begin();
        assert!(!due(turn, || None), "a copy is on its way");
        // Its end is the last one now, and the wait it starts is the one that counts.
        drop(work);
        assert!(!due(turn, || None));
        assert!(due(TURN.get(), || None));
    }

    /// Every piece of work that ends counts, the last one too, and not one that others go on
    /// after.
    #[test]
    fn the_end_of_the_last_piece_of_work_is_an_end() {
        let copy = crate::busy::begin();
        let save = crate::busy::begin();
        let before = TURN.get();
        drop(copy);
        assert_eq!(TURN.get(), before, "the save goes on");
        drop(save);
        assert_eq!(TURN.get(), before + 1);
    }

    #[test]
    fn the_private_memory_is_read_from_the_status() {
        let status = "Name:\toctosnap-app\nVmRSS:\t  132000 kB\nRssAnon:\t   35840 kB\n";
        assert_eq!(anonymous(status), Some(35840));
        let swapped = format!("{status}VmSwap:\t    1024 kB\n");
        assert_eq!(anonymous(&swapped), Some(36864));
        assert_eq!(anonymous("Name:\tx\n"), None);
    }
}
