// SPDX-License-Identifier: GPL-3.0-or-later

//! What of the document has left the editor: the unsaved dot's question (`spec/13` #11),
//! and whether a card the editor leaves behind has its picture on disk already (D47).
//!
//! Both are kept as documents, not as undo depths (D168). A depth counts steps, and an
//! undo followed by a new mark brings it back to the number it was saved at with a
//! different picture: a Save at depth 3, Ctrl+Z and a new rectangle put the dot out, and
//! the × left a card offering Trash for a file that lacked the rectangle. Two scenes are
//! equal exactly when they draw the same picture -- a `Scene` holds no rasters or caches,
//! and a command undoes and redoes by putting whole objects back -- which is the question
//! both of these ask. D167 answered it the same way for the project a render carries.

use std::path::{Path, PathBuf};

use octosnap_scene::Scene;

/// When an output was asked for: each takes its number from [`Saved::ask`] then, and
/// hands it back when the document has left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Asked(u64);

/// The document at the last Copy, Save or Pin, and at the last Save that wrote a file.
///
/// "Last" is the last one asked for, not the last to end. An SVG or a project is written
/// while the editor goes on, and a Copy or a Save asked for after it can end before it:
/// its older document, landing late, would light the dot again over a newer one that is
/// on disk.
#[derive(Debug, Clone, Default)]
pub struct Saved {
    asked: u64,
    last: Option<(Asked, Scene)>,
    file: Option<(Asked, Scene, PathBuf)>,
}

impl Saved {
    /// An output has been asked for, of the document as it is now.
    pub fn ask(&mut self) -> Asked {
        self.asked += 1;
        Asked(self.asked)
    }

    /// `scene` has left the editor, or is to count as having left it: a background the
    /// preferences applied is not a mark the user made. Ignored when something asked for
    /// after `asked` has left already.
    pub fn mark(&mut self, asked: Asked, scene: Scene) {
        if self.last.as_ref().is_none_or(|(last, _)| *last <= asked) {
            self.last = Some((asked, scene));
        }
    }

    /// [`Self::mark`] for a Save, which also remembers the file when it names one. The
    /// file is kept by its own Save's number: a Copy asked for later writes none.
    pub fn mark_to(&mut self, asked: Asked, scene: Scene, path: Option<&Path>) {
        if let Some(path) = path
            && self.file.as_ref().is_none_or(|(last, ..)| *last <= asked)
        {
            self.file = Some((asked, scene.clone(), path.to_path_buf()));
        }
        self.mark(asked, scene);
    }

    /// Whether `scene` is what last left the editor.
    #[must_use]
    pub fn holds(&self, scene: &Scene) -> bool {
        self.last.as_ref().is_some_and(|(_, last)| last == scene)
    }

    /// The file that holds `scene`'s picture, when the last Save was of exactly `scene`.
    #[must_use]
    pub fn file_of(&self, scene: &Scene) -> Option<&Path> {
        self.file.as_ref().filter(|(_, saved, _)| saved == scene).map(|(.., path)| path.as_path())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use octosnap_scene::{Base, Bounds, Command, Geometry, History, Object, Rgba, Style};

    fn rect(x: f64) -> Command {
        Command::Add(Object::new(
            0,
            0,
            Style::new(Rgba::new(1.0, 0.0, 0.0, 1.0), 3, false),
            Geometry::Rect {
                bounds: Bounds::new(x, 0.0, 100.0, 100.0),
                filled: false,
                radius: 0.0,
            },
        ))
    }

    /// The report's steps: Save at depth 3, Ctrl+Z, a new rectangle. The depth is 3
    /// again and the picture is not the saved one, so the dot is on and no card may
    /// claim the file.
    #[test]
    fn an_undo_and_a_new_mark_are_not_the_saved_document() {
        let mut scene = Scene::new(Base::new("base.png", 1000.0, 1000.0, 1.0));
        let mut history = History::new();
        for x in [0.0, 200.0, 400.0] {
            assert!(history.apply(&mut scene, rect(x)));
            history.end_gesture();
        }
        let mut saved = Saved::default();
        let asked = saved.ask();
        saved.mark_to(asked, scene.clone(), Some(Path::new("/tmp/Shot.png")));
        let at = history.depth();
        assert!(saved.holds(&scene));
        assert_eq!(saved.file_of(&scene), Some(Path::new("/tmp/Shot.png")));

        assert!(history.undo(&mut scene));
        assert!(history.apply(&mut scene, rect(600.0)));
        assert_eq!(history.depth(), at, "the depth alone cannot tell the two apart");
        assert!(!saved.holds(&scene), "the new rectangle never left the editor");
        assert_eq!(saved.file_of(&scene), None, "the file lacks the new rectangle");
    }

    /// And the other way: an undo and a redo come back to exactly the saved document, so
    /// the dot goes out again and the card has its file.
    #[test]
    fn an_undo_and_a_redo_are_the_saved_document() {
        let mut scene = Scene::new(Base::new("base.png", 1000.0, 1000.0, 1.0));
        let mut history = History::new();
        for x in [0.0, 200.0] {
            assert!(history.apply(&mut scene, rect(x)));
            history.end_gesture();
        }
        let mut saved = Saved::default();
        let asked = saved.ask();
        saved.mark_to(asked, scene.clone(), Some(Path::new("/tmp/Shot.png")));

        assert!(history.undo(&mut scene));
        assert!(!saved.holds(&scene));
        assert!(history.redo(&mut scene));
        assert!(saved.holds(&scene));
        assert_eq!(saved.file_of(&scene), Some(Path::new("/tmp/Shot.png")));
    }

    /// A Copy after a Save moves the dot's document on and leaves the file where it was:
    /// the file still holds the picture it was saved with, and only that one.
    #[test]
    fn a_copy_keeps_the_file_for_the_document_it_holds() {
        let mut scene = Scene::new(Base::new("base.png", 1000.0, 1000.0, 1.0));
        let mut history = History::new();
        assert!(history.apply(&mut scene, rect(0.0)));
        let mut saved = Saved::default();
        let asked = saved.ask();
        saved.mark_to(asked, scene.clone(), Some(Path::new("/tmp/Shot.png")));
        let on_disk = scene.clone();

        assert!(history.apply(&mut scene, rect(200.0)));
        let asked = saved.ask();
        saved.mark(asked, scene.clone());
        assert!(saved.holds(&scene));
        assert_eq!(saved.file_of(&scene), None);
        assert_eq!(saved.file_of(&on_disk), Some(Path::new("/tmp/Shot.png")));

        // A Save that names no file is still a Save for the dot, and keeps the old file.
        assert!(history.apply(&mut scene, rect(400.0)));
        let asked = saved.ask();
        saved.mark_to(asked, scene.clone(), None);
        assert!(saved.holds(&scene));
        assert_eq!(saved.file_of(&on_disk), Some(Path::new("/tmp/Shot.png")));
    }

    /// An SVG of a large photograph is asked for, more is drawn, and a Save ends before
    /// the SVG has: the Save is what stands, for the dot and for the card's file. A Copy
    /// asked for after a Save that ends late keeps the dot, and that Save keeps its file.
    #[test]
    fn an_older_output_that_ends_late_does_not_replace_a_newer_one() {
        let mut scene = Scene::new(Base::new("base.png", 1000.0, 1000.0, 1.0));
        let mut history = History::new();
        assert!(history.apply(&mut scene, rect(0.0)));
        let mut saved = Saved::default();
        let (svg, first) = (saved.ask(), scene.clone());
        assert!(history.apply(&mut scene, rect(200.0)));
        let (save, second) = (saved.ask(), scene.clone());

        saved.mark_to(save, second.clone(), Some(Path::new("/tmp/Shot.png")));
        saved.mark(svg, first.clone());
        assert!(saved.holds(&second), "the dot stays out");
        assert!(!saved.holds(&first));
        saved.mark_to(svg, first, Some(Path::new("/tmp/Old.png")));
        assert_eq!(saved.file_of(&second), Some(Path::new("/tmp/Shot.png")));

        assert!(history.apply(&mut scene, rect(400.0)));
        let slow = saved.ask();
        let third = scene.clone();
        assert!(history.apply(&mut scene, rect(600.0)));
        let copy = saved.ask();
        saved.mark(copy, scene.clone());
        saved.mark_to(slow, third.clone(), Some(Path::new("/tmp/Third.png")));
        assert!(saved.holds(&scene), "the Copy was asked for last");
        assert_eq!(saved.file_of(&third), Some(Path::new("/tmp/Third.png")));
    }
}
