// SPDX-License-Identifier: GPL-3.0-or-later

//! What the first card of a run costs more than a later one, paid while the user is still
//! selecting (D211).
//!
//! In ten weeks of one user's journal the first card came up 522 ms after the capture at the
//! median and a later one 189 ms, and the difference was the app's. Timed step by step in a
//! nested shell, building the card is 5 ms either way. What the first one waits for is its
//! window being realized, 76 to 100 ms against 2 to 6: GTK loads Vulkan and the driver, and
//! asks it for a device. And if GTK and the driver have no compiled shaders on disk, as after
//! a driver update or on a new install, the first frame with the card in it takes another
//! 300 to 500 ms, on the main loop. Fonts, icons and the stylesheet were a millisecond
//! together.
//!
//! So a window is realized and never shown. A window that is not mapped has no place on the
//! screen: the compositor has nothing to focus, to list or to draw. It is closed again at
//! once, because what the first card needs stays without it: the libraries, loaded.
//!
//! And the shapes a card is made of are drawn into a texture nobody looks at, which leaves
//! their shaders compiled and on disk. Once for a driver and a GTK, not once a run: GTK makes
//! such a texture one that programs can share, and sets up OpenGL beside Vulkan for that, 7 MB
//! and six threads that stay until the app ends.
//!
//! Only when a capture has begun, and never at login: the driver is 60 MB and more that a
//! service nobody has used yet does not hold (`spec/10` §7's idle row, D128).

use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Instant;

use adw::prelude::*;
use gtk::gdk;
use gtk::glib;
use gtk::graphene;
use gtk::gsk;
use octosnap_core::actions::AfterAction;
use octosnap_core::capture::CaptureMode;
use octosnap_core::qao::SHADOW_MARGIN;
use tracing::{info, warn};

use crate::qao::style::RADIUS;
use crate::settings::Settings;

thread_local! {
    /// Nothing is left to get ready: this has run, or a window has been shown and paid.
    static WARM: Cell<bool> = const { Cell::new(false) };
}

pub fn register(app: &adw::Application) {
    app.connect_window_added(|_, _| WARM.set(true));
}

/// A capture has begun in `mode`, as the extension names it, and its selection is under way.
pub fn arm(mode: Option<&str>) {
    if WARM.get() {
        return;
    }
    let shows_card =
        Settings::load().screenshot_policy().configured.contains(&AfterAction::ShowOverlay);
    if !card_expected(mode, shows_card) {
        return;
    }
    WARM.set(true);
    let started = Instant::now();
    if let Some(drawn) = warm(&glib::user_cache_dir().join("octosnap").join("shaders")) {
        #[allow(clippy::cast_possible_truncation)]
        let ms = started.elapsed().as_millis() as u64;
        info!(ms, drawn, "ready for the first card");
    } else {
        warn!("could not get ready for the first card; it will take as long as it did");
    }
}

/// Whether the capture is likely to end in a card. A text capture never does (D171).
fn card_expected(mode: Option<&str>, shows_card: bool) -> bool {
    shows_card && mode != Some(CaptureMode::Ocr.as_wire())
}

/// Realizes a window, and draws a card's shapes with its renderer unless `note` says that
/// this driver and this GTK have drawn them. Whether they were drawn, or `None` without a
/// renderer, on a display GTK cannot draw to.
fn warm(note: &Path) -> Option<bool> {
    // Not the application's window: that would take a number, and the first card is
    // `window/1` to the extension and to everything that reads its log.
    let window = gtk::Window::new();
    WidgetExt::realize(&window);
    let drawn = window.renderer().and_then(|renderer| {
        let drivers = drivers_in(&std::fs::read_to_string("/proc/self/maps").unwrap_or_default());
        if have_drawn(note, &drivers) {
            return Some(false);
        }
        // Fading in, when the whole card is drawn aside and blended, and at rest.
        for opacity in [0.5, 1.0] {
            renderer.render_texture(&card_shapes(opacity)?, None);
        }
        // Beside the compiled shaders in the user's cache, so that whoever clears it clears
        // both.
        let noted = note.parent().map_or(Ok(()), std::fs::create_dir_all);
        if let Err(e) = noted.and_then(|()| std::fs::write(note, &drivers)) {
            warn!("could not note which driver a card's shapes were drawn with: {e}");
        }
        Some(true)
    });
    window.destroy();
    drawn
}

/// Whether `note` names just these drivers. Without a name nothing is known of them.
fn have_drawn(note: &Path, drivers: &str) -> bool {
    !drivers.is_empty() && std::fs::read_to_string(note).is_ok_and(|noted| noted == drivers)
}

/// GTK and the Vulkan drivers in a process's memory map, each by its inode and its path. An
/// update is written beside the file it replaces, so it always has another inode, where a
/// Flatpak runtime's files all have the same date.
fn drivers_in(maps: &str) -> String {
    let files: BTreeSet<String> = maps
        .lines()
        .filter_map(|line| {
            // Address, permissions, offset and device, which are other ones the next time.
            let mut fields = line.split_whitespace().skip(4);
            let (inode, path) = (fields.next()?, fields.next()?);
            let name = path.rsplit('/').next()?;
            ["libgtk-4", "vulkan", "nvidia"]
                .iter()
                .any(|part| name.contains(part))
                .then(|| format!("{inode} {path}\n"))
        })
        .collect();
    files.into_iter().collect()
}

/// What the renderer is asked for by a card (`qao::card::build_body`, `qao::style`): a blurred
/// shadow, a rounded body with a picture over it, and a hairline round the edge. The shaders
/// go by the kind of shape and not by its size or its colour.
fn card_shapes(opacity: f64) -> Option<gsk::RenderNode> {
    let margin = SHADOW_MARGIN as f32;
    let body = graphene::Rect::new(margin, margin, 64.0, 48.0);
    let rounded = gsk::RoundedRect::from_rect(body, RADIUS as f32);
    let black = gdk::RGBA::BLACK;
    let pixels = glib::Bytes::from_static(&[0xff; 4 * 4 * 4]);
    let picture = gdk::MemoryTexture::new(4, 4, gdk::MemoryFormat::R8g8b8a8, &pixels, 4 * 4);

    let snapshot = gtk::Snapshot::new();
    snapshot.push_opacity(opacity);
    snapshot.append_outset_shadow(&rounded, &black.with_alpha(0.45), 0.0, 4.0, 0.0, margin - 4.0);
    snapshot.push_rounded_clip(&rounded);
    snapshot.append_color(&black, &body);
    snapshot.append_texture(&picture, &body);
    snapshot.pop();
    snapshot.append_border(&rounded, &[1.0; 4], &[black.with_alpha(0.55); 4]);
    snapshot.pop();
    snapshot.to_node()
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn only_a_capture_that_ends_in_a_card_is_prepared_for() {
        assert!(card_expected(Some("all-in-one"), true));
        assert!(card_expected(Some("window"), true));
        // An extension that does not say, and one whose word this app does not know.
        assert!(card_expected(None, true));
        assert!(card_expected(Some("something-new"), true));
        assert!(!card_expected(Some("ocr"), true), "a text capture shows no card");
        assert!(!card_expected(Some("area"), false), "the after-capture plan has no card");
    }

    /// The same libraries at other addresses, as in every run, are the same drivers. One that
    /// was updated is not.
    #[test]
    fn a_cards_shapes_are_drawn_once_for_a_driver() {
        let map = |base: &str, device: &str, intel: &str| {
            format!(
                "{base}000-{base}9ff r--p 00000000 {device} 18128205   /usr/lib/libgtk-4.so.1.2200.5\n\
                 {base}a00-{base}aff r-xp 00100000 {device} 18128205   /usr/lib/libgtk-4.so.1.2200.5\n\
                 {base}b00-{base}bff r--p 00000000 {device} {intel}   /usr/lib/libvulkan_intel.so\n\
                 {base}c00-{base}cff r--p 00000000 {device} 77   /usr/lib/libGLX_nvidia.so.550.120\n\
                 {base}d00-{base}dff r--p 00000000 {device} 88   /usr/lib/libc.so.6\n\
                 {base}e00-{base}eff rw-p 00000000 00:00 0\n\
                 {base}f00-{base}fff rw-p 00000000 00:00 0   [heap]\n"
            )
        };
        let drivers = drivers_in(&map("7853f1b3f", "fc:01", "42"));
        assert_eq!(
            drivers,
            "18128205 /usr/lib/libgtk-4.so.1.2200.5\n\
             42 /usr/lib/libvulkan_intel.so\n\
             77 /usr/lib/libGLX_nvidia.so.550.120\n"
        );
        assert_eq!(drivers, drivers_in(&map("5d8dcaded", "fd:00", "42")));

        let dir = tempfile::tempdir().expect("tempdir");
        let note = dir.path().join("shaders");
        assert!(!have_drawn(&note, &drivers), "nothing is noted yet");
        std::fs::write(&note, &drivers).expect("the note");
        assert!(have_drawn(&note, &drivers));
        assert!(!have_drawn(&note, &drivers_in(&map("7853f1b3f", "fc:01", "43"))));
        std::fs::write(&note, "").expect("the note");
        assert!(!have_drawn(&note, ""), "drivers nobody could name are drawn with every time");
    }
}
