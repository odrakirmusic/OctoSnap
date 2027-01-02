// SPDX-License-Identifier: GPL-3.0-or-later

//! The pictures an editor opens on, each decoded on a thread of its own while the window
//! is built.
//!
//! A PNG the size of a screen takes tens of milliseconds to read and a 4K wallpaper some
//! hundreds, and they were read one after the other on the main loop once every widget
//! existed, so all of it was added to the time before the window showed anything. Started
//! as the editor is asked for, the reads overlap each other and the window's construction.
//! Whoever needs a picture waits for it there, so the first frame still has it: a document
//! that drew once without its picture and again with it would be showing its own loading.
//!
//! The loader is the one the editor always used, `gdk::Texture::from_filename`, which GTK
//! documents as safe on any thread, so the pixels are the same.

use std::thread::JoinHandle;

use gtk::gdk;
use gtk::glib;
use octosnap_scene::{Background, Geometry, Scene};

/// One picture on its way.
#[derive(Debug)]
pub struct Decoding {
    file: String,
    /// `None` when no thread could be started, and the file is then read by the waiter.
    worker: Option<JoinHandle<Result<gdk::Texture, glib::Error>>>,
}

impl Decoding {
    pub fn start(file: String) -> Self {
        let read = file.clone();
        let worker = std::thread::Builder::new()
            .name("editor-decode".to_owned())
            .spawn(move || gdk::Texture::from_filename(read))
            .ok();
        Self { file, worker }
    }

    #[must_use]
    pub fn file(&self) -> &str {
        &self.file
    }

    /// The picture, waiting for it if it is not read yet. A worker that could not be
    /// started, or that died, is made up for by reading the file here.
    pub fn wait(self) -> Result<gdk::Texture, glib::Error> {
        match self.worker.and_then(|worker| worker.join().ok()) {
            Some(read) => read,
            None => gdk::Texture::from_filename(self.file),
        }
    }
}

/// The picture an object draws from a file of its own: a background's image, or an inserted
/// one.
#[must_use]
pub(super) fn picture_of(geometry: &Geometry) -> Option<&str> {
    match geometry {
        Geometry::Background { params, .. } => match &params.background {
            Background::Image { file } => Some(file),
            _ => None,
        },
        Geometry::Image { file, .. } => Some(file),
        _ => None,
    }
}

/// The files a document shows as it opens, the base picture first.
///
/// `document` is a project or a card's document, which names its own pictures: its base,
/// its background's image and the images dropped into it. Without one the base is the
/// capture, and `fill` is the background the editor is about to put behind it.
#[must_use]
pub fn opening_pictures(
    capture: &str,
    document: Option<&Scene>,
    fill: Option<&Background>,
) -> Vec<String> {
    let mut files = vec![document.map_or_else(|| capture.to_owned(), |s| s.base.file.clone())];
    // Not a hidden one's: nothing would ask for it.
    let shown = document.into_iter().flat_map(Scene::objects).filter(|object| object.shown());
    let images = shown.filter_map(|object| picture_of(&object.geometry));
    let fill = match fill {
        Some(Background::Image { file }) => Some(file.as_str()),
        _ => None,
    };
    for file in images.chain(fill) {
        if !files.iter().any(|held| held == file) {
            files.push(file.to_owned());
        }
    }
    files
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use gtk::prelude::*;
    use octosnap_scene::{Base, Bounds, Object, Style};

    #[test]
    fn a_picture_read_on_its_own_thread_is_the_one_asked_for() {
        let path = std::env::temp_dir().join(format!("octosnap-decode-{}.png", std::process::id()));
        {
            let file = std::fs::File::create(&path).unwrap();
            let mut encoder = png::Encoder::new(file, 3, 2);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header().unwrap().write_image_data(&[200; 24]).unwrap();
        }
        let name = path.to_string_lossy().into_owned();
        // The worker itself: `wait` reads the file on the caller's thread when there is
        // no answer from one, so it cannot tell a worker that works from none.
        let mut decoding = Decoding::start(name.clone());
        assert_eq!(decoding.file(), name);
        let worker = decoding.worker.take().expect("a thread");
        let texture = worker.join().expect("the worker did not panic").unwrap();
        assert_eq!((texture.width(), texture.height()), (3, 2));
        // And with no worker to answer, as when no thread could be started.
        assert_eq!(decoding.wait().unwrap().width(), 3);
        let texture = Decoding::start(name).wait().unwrap();
        assert_eq!((texture.width(), texture.height()), (3, 2));
        std::fs::remove_file(&path).unwrap();
        assert!(Decoding::start(path.to_string_lossy().into_owned()).wait().is_err());
    }

    #[test]
    fn a_new_capture_opens_on_itself_and_on_the_image_laid_behind_it() {
        let wallpaper = Background::Image { file: "wall.jpg".to_owned() };
        assert_eq!(opening_pictures("shot.png", None, Some(&wallpaper)), ["shot.png", "wall.jpg"]);
        assert_eq!(opening_pictures("shot.png", None, None), ["shot.png"]);
    }

    #[test]
    fn a_document_names_its_own_pictures() {
        let mut scene = Scene::new(Base::new("base.png", 800.0, 600.0, 1.0));
        for file in ["inserted.png", "inserted.png", "base.png"] {
            let geometry = Geometry::Image {
                bounds: Bounds::new(0.0, 0.0, 10.0, 10.0),
                file: file.to_owned(),
                orientation: Default::default(),
            };
            scene.add(Object::new(scene.len() as i32, 0, Style::default(), geometry));
        }
        assert_eq!(opening_pictures("shot.png", Some(&scene), None), ["base.png", "inserted.png"]);
    }
}
