// SPDX-License-Identifier: GPL-3.0-or-later

//! What an editor has given a worker and not finished with: a pasted or dropped picture
//! being written out, a project being saved, an SVG's picture being encoded.
//!
//! Each is finished on the main loop by a closure, which runs once the worker is done, or
//! sooner when something cannot go ahead without it: a close, an output, a second save,
//! the app quitting. That one waits for the worker, never for longer than the work took
//! when it ran on the main loop. Work of one [`Work`] is finished in the order it was
//! begun, so two pastes land as they were asked for, and never waits behind another kind:
//! an undo while an SVG is encoded must not wait for the SVG.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::rc::{Rc, Weak};
use std::time::Duration;

use gtk::glib;
use tracing::warn;

use super::window::Editor;

/// What is left of a piece of work: waiting for its worker, if it must, and doing on the
/// main loop what the answer asks for. False when what was asked for failed.
type Finish<C> = Box<dyn FnOnce(&C) -> bool>;

/// A piece of work under way: whether its worker has answered, and what is left of it.
type Waiting<C> = (Rc<Cell<bool>>, Finish<C>);

/// The work under way, the oldest first.
pub(super) struct Queue<C> {
    waiting: RefCell<VecDeque<Waiting<C>>>,
}

impl<C> Default for Queue<C> {
    fn default() -> Self {
        Self { waiting: RefCell::new(VecDeque::new()) }
    }
}

impl<C> Queue<C> {
    /// Takes a piece of work, and answers with the flag to raise when its worker is done.
    fn push(&self, finish: Finish<C>) -> Rc<Cell<bool>> {
        let done = Rc::new(Cell::new(false));
        self.waiting.borrow_mut().push_back((Rc::clone(&done), finish));
        done
    }

    /// Finishes what can be finished without waiting: from the oldest, as far as the
    /// workers have answered.
    fn finish_done(&self, on: &C) {
        while let Some(finish) = self.take(|done| done.get()) {
            finish(on);
        }
    }

    /// Finishes everything, waiting for the workers. False if anything failed.
    fn finish_all(&self, on: &C) -> bool {
        let mut whole = true;
        while let Some(finish) = self.take(|_| true) {
            whole &= finish(on);
        }
        whole
    }

    /// The oldest piece of work, if `ready` accepts it. Out of the cell before it is run,
    /// because it may well begin or finish more.
    fn take(&self, ready: impl Fn(&Cell<bool>) -> bool) -> Option<Finish<C>> {
        let mut waiting = self.waiting.borrow_mut();
        let (done, _) = waiting.front()?;
        if !ready(done) {
            return None;
        }
        waiting.pop_front().map(|(_, finish)| finish)
    }
}

/// The kinds of work, each finished in its own order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Work {
    /// A picture being written, before it goes into the document.
    Picture,
    /// A project being saved.
    Project,
    /// An SVG's picture being encoded, before the file is written.
    Vector,
}

/// One queue for each [`Work`].
#[derive(Default)]
pub(super) struct Pending([Queue<Editor>; 3]);

impl Pending {
    fn of(&self, work: Work) -> &Queue<Editor> {
        let Self([pictures, projects, vectors]) = self;
        match work {
            Work::Picture => pictures,
            Work::Project => projects,
            Work::Vector => vectors,
        }
    }
}

thread_local! {
    /// The editors that are open, and those closed with work still under way, for
    /// [`finish_every_editor`].
    static OPENED: RefCell<Vec<Weak<Editor>>> = const { RefCell::new(Vec::new()) };
    /// How many of [`deliver`]'s are under way.
    static DELIVERING: Cell<usize> = const { Cell::new(0) };
}

/// How long the end of the process waits for what [`deliver`] was given. A copy asks the
/// extension, which may be gone already at a logout.
const DELIVERED_WITHIN: Duration = Duration::from_secs(2);

/// Notes that `editor` is open: the process must not end before what it has under way is
/// done and its marks are kept.
pub(super) fn opened(editor: &Rc<Editor>) {
    OPENED.with_borrow_mut(|opened| {
        opened.retain(|known| known.strong_count() > 0);
        opened.push(Rc::downgrade(editor));
    });
}

/// Runs `delivery` on the main loop: what becomes of an export once it is written, a save
/// into the user's folder or a copy. [`finish_every_editor`] waits for it.
pub(crate) fn deliver(delivery: impl Future<Output = ()> + 'static) {
    DELIVERING.set(DELIVERING.get() + 1);
    glib::spawn_future_local(async move {
        let _busy = crate::busy::begin();
        delivery.await;
        DELIVERING.set(DELIVERING.get() - 1);
    });
}

/// Finishes what every editor has under way, its export included, and keeps the marks of
/// those still open. For a quit or a signal, which end the main loop without closing a
/// window: a save asked for must still be written, and what was drawn must not go without
/// a word (D222).
pub(crate) fn finish_every_editor() {
    settle_every_editor();
    finish_deliveries(DELIVERED_WITHIN);
}

/// [`finish_every_editor`] for the end of the session, which the app is told of while its
/// main loop runs. The process ends after it, and finds nothing left to do.
pub(crate) async fn finish_every_editor_first() {
    settle_every_editor();
    delivered(DELIVERED_WITHIN).await;
}

/// What [`finish_every_editor`] does by itself, once for each editor.
fn settle_every_editor() {
    let opened = OPENED.with_borrow_mut(std::mem::take);
    for editor in opened.iter().filter_map(Weak::upgrade) {
        editor.settle_pending();
        editor.settle_export();
        editor.keep_marks();
    }
}

/// Runs the main loop, which has ended, until everything given to [`deliver`] is done, or
/// until `limit` has passed.
fn finish_deliveries(limit: Duration) {
    if DELIVERING.get() > 0 {
        glib::MainContext::ref_thread_default().block_on(delivered(limit));
    }
}

/// Waits until everything given to [`deliver`] is done, or until `limit` has passed.
async fn delivered(limit: Duration) {
    let done = async {
        while DELIVERING.get() > 0 {
            glib::timeout_future(Duration::from_millis(5)).await;
        }
    };
    if glib::future_with_timeout(limit, done).await.is_err() {
        warn!("the app ends before a save or a copy from the editor is done");
    }
}

impl Editor {
    /// Runs `work` on a worker and then `then` on the main loop with its answer, or with
    /// `None` if the worker died. `then` answers false when what was asked for failed.
    pub(super) fn on_worker_then<T: Send + 'static>(
        self: &Rc<Self>,
        kind: Work,
        work: impl FnOnce() -> T + Send + 'static,
        then: impl FnOnce(&Editor, Option<T>) -> bool + 'static,
    ) {
        let (answer, ended) = super::export::on_worker(work);
        let finish = Box::new(move |editor: &Editor| then(editor, answer.recv().ok()));
        let done = self.pending.of(kind).push(finish);
        self.finish_when(kind, done, ended);
    }

    /// Holds the editor until the worker is done, so that what was asked for is done
    /// however the window goes meanwhile.
    fn finish_when(
        self: &Rc<Self>,
        kind: Work,
        done: Rc<Cell<bool>>,
        ended: impl Future + 'static,
    ) {
        let editor = Rc::clone(self);
        glib::spawn_future_local(async move {
            ended.await;
            done.set(true);
            editor.pending.of(kind).finish_done(&editor);
        });
    }

    /// Finishes the work of one kind, waiting for its workers. False if any of it failed.
    pub(super) fn settle(&self, kind: Work) -> bool {
        self.pending.of(kind).finish_all(self)
    }

    /// [`Self::settle`] for every kind: everything under way but the PNG export.
    pub(super) fn settle_pending(&self) -> bool {
        // Each is finished, whatever the one before it answered.
        let whole = [Work::Picture, Work::Project, Work::Vector].map(|kind| self.settle(kind));
        !whole.contains(&false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Landed = RefCell<Vec<u32>>;

    fn land(n: u32, whole: bool) -> Finish<Landed> {
        Box::new(move |landed| {
            landed.borrow_mut().push(n);
            whole
        })
    }

    /// A save is a future of the main loop, which a quit has ended by the time an export is
    /// finished: without this it left an empty file, or none.
    #[test]
    fn the_end_waits_for_a_delivery_and_not_for_ever() {
        let context = glib::MainContext::new();
        let waited = context.with_thread_default(|| {
            let saved = Rc::new(Cell::new(false));
            deliver({
                let saved = Rc::clone(&saved);
                async move {
                    glib::timeout_future(Duration::from_millis(30)).await;
                    saved.set(true);
                }
            });
            finish_deliveries(Duration::from_secs(30));
            assert!(saved.get());
            // An extension that is gone never answers a copy.
            deliver(std::future::pending());
            let started = std::time::Instant::now();
            finish_deliveries(Duration::from_millis(30));
            started.elapsed()
        });
        assert!(waited.is_ok_and(|waited| waited < Duration::from_secs(10)));
    }

    #[test]
    fn work_is_finished_in_the_order_it_was_begun() {
        let (queue, landed) = (Queue::default(), Landed::default());
        let first = queue.push(land(1, true));
        let second = queue.push(land(2, true));
        queue.push(land(3, true));
        // The second worker is quicker: its work waits for the first's.
        second.set(true);
        queue.finish_done(&landed);
        assert!(landed.borrow().is_empty());
        first.set(true);
        queue.finish_done(&landed);
        assert_eq!(*landed.borrow(), [1, 2]);
    }

    #[test]
    fn finishing_everything_says_whether_anything_failed() {
        let (queue, landed) = (Queue::default(), Landed::default());
        queue.push(land(1, false));
        queue.push(land(2, true));
        assert!(!queue.finish_all(&landed));
        assert_eq!(*landed.borrow(), [1, 2], "a failure does not stop the rest");
        assert!(queue.finish_all(&landed), "nothing left");
        assert_eq!(*landed.borrow(), [1, 2], "and nothing twice");
    }

    /// A piece of work that finishes or begins more while it runs.
    #[test]
    fn work_may_settle_the_queue_it_is_in() {
        let (queue, landed) = (Rc::new(Queue::<Landed>::default()), Landed::default());
        let inner = Rc::clone(&queue);
        queue.push(Box::new(move |landed| {
            landed.borrow_mut().push(1);
            inner.finish_all(landed)
        }));
        queue.push(land(2, true));
        assert!(queue.finish_all(&landed));
        assert_eq!(*landed.borrow(), [1, 2]);
    }
}
