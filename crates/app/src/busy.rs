// SPDX-License-Identifier: GPL-3.0-or-later

//! Work for the user that no window of the app shows: a copy on its way to the clipboard, a
//! save, a capture being read, a language pack being downloaded. A restart for an update
//! waits until there is none (D218, `update.rs`).

use std::cell::Cell;
use std::time::{Duration, Instant};

thread_local! {
    static UNDER_WAY: Cell<usize> = const { Cell::new(0) };
    /// When a piece of work last ended.
    static ENDED: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// A piece of work, under way for as long as this lives.
#[derive(Debug)]
#[must_use = "the work counts as under way only while this is held"]
pub struct Busy(());

/// Says that a piece of work has begun. The future that does it keeps the answer, so that
/// the work ends with the future on every way out, being dropped among them.
pub fn begin() -> Busy {
    crate::update::something_begins();
    UNDER_WAY.set(UNDER_WAY.get() + 1);
    Busy(())
}

/// Whether any work is under way.
#[must_use]
pub fn is_busy() -> bool {
    UNDER_WAY.get() > 0
}

/// Whether any work has ended this lately.
#[must_use]
pub fn ended_within(lately: Duration) -> bool {
    ENDED.get().is_some_and(|ended| ended.elapsed() < lately)
}

impl Drop for Busy {
    fn drop(&mut self) {
        UNDER_WAY.set(UNDER_WAY.get().saturating_sub(1));
        ENDED.set(Some(Instant::now()));
        if UNDER_WAY.get() == 0 {
            crate::give_back::later();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_is_busy_until_the_last_piece_of_work_ends() {
        assert!(!is_busy());
        let copy = begin();
        let save = begin();
        assert!(is_busy());
        drop(copy);
        assert!(is_busy(), "the save goes on");
        drop(save);
        assert!(!is_busy());
    }

    /// A window that goes can drop a future half way.
    #[test]
    fn work_ends_with_a_future_that_is_dropped() {
        let mut work = Box::pin(async {
            let _busy = begin();
            std::future::pending::<()>().await;
        });
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(work.as_mut().poll(&mut context).is_pending());
        assert!(is_busy());
        drop(work);
        assert!(!is_busy());
    }
}
