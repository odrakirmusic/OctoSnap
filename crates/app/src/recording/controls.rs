// SPDX-License-Identifier: GPL-3.0-or-later
//! `spec/06` §3's controls pill: a small window with the elapsed time, Stop and Trash,
//! placed by the extension *outside* the recorded rectangle (role `recorder`) so it never
//! ends up in the GIF. A GIF has no pause, resume, restart or audio (D68), so the pill is
//! three things wide.
//!
//! The window is mapped but never `present()`ed, like a QAO card (`spec/01` §5's
//! "never focus-steal"): the extension positions it and it accepts clicks where it lands.

use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;

use octosnap_core::Rect;
use octosnap_media::text;

use crate::first_frame::FirstFrame;

/// `spec/09` §3: the controls fade in over 150 ms.
const APPEAR_MS: u32 = 150;

/// The gap between the recorded rectangle and the controls.
const GAP: i32 = 8;

/// The recorder's on-screen controls. Owns one undecorated window.
#[derive(Debug)]
pub struct Pill {
    window: gtk::ApplicationWindow,
    time: gtk::Label,
    first_frame: FirstFrame,
}

impl Pill {
    /// Builds and maps the pill. `on_stop` and `on_trash` fire when their buttons are
    /// clicked; the controller decides what they mean (Trash confirms first).
    pub fn new(
        app: &adw::Application,
        on_stop: impl Fn() + 'static,
        on_trash: impl Fn() + 'static,
    ) -> Rc<Self> {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("octosnap-recorder")
            .decorated(false)
            .resizable(false)
            .deletable(false)
            .build();
        window.add_css_class("octosnap-recorder");

        // The room round the controls is the stylesheet's padding, not margins: the dark
        // shape is this box, and a margin is outside it, so the buttons met its edge inside
        // a transparent ring that took the clicks meant for what was under it (D152).
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);

        // The red dot `spec/06` §3 puts beside the timer, matching the panel indicator.
        let dot = gtk::Image::from_icon_name("media-record-symbolic");
        dot.add_css_class("octosnap-rec-dot");
        dot.set_can_target(false);

        let time = gtk::Label::new(Some(&text::elapsed_label(0)));
        time.add_css_class("octosnap-rec-time");
        time.set_width_chars(5);

        let stop = gtk::Button::from_icon_name("media-playback-stop-symbolic");
        stop.set_tooltip_text(Some("Stop"));
        stop.add_css_class("octosnap-rec-stop");
        stop.connect_clicked(move |_| on_stop());

        let trash = gtk::Button::from_icon_name("user-trash-symbolic");
        trash.set_tooltip_text(Some("Discard"));
        trash.add_css_class("octosnap-rec-trash");
        trash.connect_clicked(move |_| on_trash());

        row.append(&dot);
        row.append(&time);
        row.append(&stop);
        row.append(&trash);
        window.set_child(Some(&row));

        // `spec/09` §3's "Recorder | controls appear | 150 ms | ease-out", played on map
        // because libadwaita skips an animation on a widget that is not mapped yet. The
        // map handler holding the animation is not a cycle: an animation holds its widget
        // and its target's object only weakly. With animations off it lands at once.
        window.set_opacity(0.0);
        let target = adw::PropertyAnimationTarget::new(&window, "opacity");
        let appear = adw::TimedAnimation::builder()
            .widget(&window)
            .value_from(0.0)
            .value_to(1.0)
            .duration(APPEAR_MS)
            .easing(adw::Easing::EaseOutCubic)
            .target(&target)
            .build();
        window.connect_map(move |_| appear.play());

        // Mapped, not presented: the extension gives it a place and it takes clicks there
        // without ever stealing focus from what the user is recording.
        window.set_visible(true);
        let first_frame = FirstFrame::of(&window);

        Rc::new(Self { window, time, first_frame })
    }

    /// Resolves once the pill has painted its first frame, when the extension can find it
    /// to place (D176).
    pub fn first_frame(&self) -> FirstFrame {
        self.first_frame.clone()
    }

    /// The GTK object path the extension addresses this window by (`docs/spikes/01-02`),
    /// the same shape a card uses.
    #[must_use]
    pub fn object_path(&self) -> Option<String> {
        let app = self.window.application()?;
        let base = app.dbus_object_path()?;
        Some(format!("{base}/window/{}", self.window.id()))
    }

    /// The size it wants, asked of GTK for the reason `ocr::pill` gives.
    #[must_use]
    pub fn size(&self) -> (i32, i32) {
        let natural = |orientation| self.window.measure(orientation, -1).1;
        (natural(gtk::Orientation::Horizontal), natural(gtk::Orientation::Vertical))
    }

    /// The window, so the confirmation dialog has a parent to present on.
    #[must_use]
    pub fn window(&self) -> &gtk::ApplicationWindow {
        &self.window
    }

    /// Updates the timer to the recording's own clock.
    pub fn set_elapsed(&self, elapsed: Duration) {
        let ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        self.time.set_text(&text::elapsed_label(ms));
    }

    /// Takes the pill off the screen. Idempotent.
    pub fn close(&self) {
        self.window.destroy();
    }
}

impl Drop for Pill {
    fn drop(&mut self) {
        // A pill dropped without `close` -- the controller was torn down -- must not leave
        // a window behind.
        self.window.destroy();
    }
}

/// Where the controls go for a recording of `rect`. The first of `work_areas` is the one of the
/// monitor it is on.
///
/// Under it, else over it, else beside it, where all of them is on that monitor; else on
/// another one, as near to that as they can be. They were asked for under it always, for the
/// compositor to keep on the screen, and what it keeps a window on is the box around every
/// monitor: below an area at the foot of the shorter of two there is nothing that shows them
/// (D229). On a single monitor it held them at the foot of the area, in the recording, with room
/// over it. What is recorded has no outside if it is all there is. Then they are in its corner,
/// since a recording nobody can stop is worse than one with its controls in it.
#[must_use]
pub fn spot(rect: Rect, pill: (i32, i32), work_areas: &[Rect]) -> (i32, i32) {
    let (width, height) = pill;
    let (right, bottom) = (rect.x + rect.width, rect.y + rect.height);
    // Where they would be on each side, and whether that side is one of the upright two.
    let sides = [
        (rect.x, bottom + GAP, true),
        (rect.x, rect.y - GAP - height, true),
        (right + GAP, bottom - height, false),
        (rect.x - GAP - width, bottom - height, false),
    ];
    let along = |want: i32, from: i32, room: i32| want.min(from + room).max(from);
    for (nth, area) in work_areas.iter().enumerate() {
        let free = sides.iter().filter_map(|&(want_x, want_y, upright)| {
            let x = along(want_x, area.x, area.width - width);
            let y = along(want_y, area.y, area.height - height);
            let beyond = if upright {
                y >= bottom || y + height <= rect.y
            } else {
                x >= right || x + width <= rect.x
            };
            let whole = i64::from(width) * i64::from(height);
            if !beyond || Rect::new(x, y, width, height).overlap_area(*area) != whole {
                return None;
            }
            // Where it is, a side without room for the whole gap comes after the others. On
            // another monitor it is the nearest: that one can begin further off than the gap,
            // after a bar, a dock, or the space the other layout leaves at 200 % (D226).
            let (aside, off) = (want_x.abs_diff(x), want_y.abs_diff(y));
            let moved = match (nth, upright) {
                (0, true) => off,
                (0, false) => aside,
                _ => aside + off,
            };
            Some((moved, (x, y)))
        });
        if let Some((_, place)) = free.min_by_key(|&(moved, _)| moved) {
            return place;
        }
    }
    match work_areas.first() {
        Some(area) => {
            (along(rect.x, area.x, area.width - width), (area.y + area.height - height).max(area.y))
        }
        None => (rect.x, bottom + GAP),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PILL: (i32, i32) = (160, 44);
    /// A laptop's panel under GNOME's bar, and a taller screen on its right.
    const PANEL: Rect = Rect::new(0, 32, 1920, 1048);
    const TALLER: Rect = Rect::new(1920, 0, 2560, 1440);

    #[test]
    fn the_controls_are_under_the_area() {
        assert_eq!(spot(Rect::new(200, 150, 320, 240), PILL, &[PANEL]), (200, 398));
        // And still on the screen beside its edge.
        assert_eq!(spot(Rect::new(1820, 150, 100, 240), PILL, &[PANEL]), (1760, 398));
    }

    #[test]
    fn at_the_foot_of_the_shorter_screen_they_are_over_it() {
        // Under it there is the taller screen's height and nothing to show it.
        let area = Rect::new(200, 700, 600, 370);
        assert_eq!(spot(area, PILL, &[PANEL, TALLER]), (200, 648));
        assert_eq!(spot(area, PILL, &[PANEL]), (200, 648));
    }

    #[test]
    fn an_area_as_high_as_the_screen_has_them_beside_it() {
        assert_eq!(spot(Rect::new(300, 32, 600, 1048), PILL, &[PANEL]), (908, 1036));
        assert_eq!(spot(Rect::new(1300, 32, 620, 1048), PILL, &[PANEL]), (1132, 1036));
    }

    #[test]
    fn a_whole_screen_has_them_on_the_other_one() {
        let whole = Rect::new(0, 0, 1920, 1080);
        assert_eq!(spot(whole, PILL, &[PANEL, TALLER]), (1928, 1036));
        assert_eq!(spot(TALLER, PILL, &[TALLER, PANEL]), (1752, 1036));
    }

    #[test]
    fn a_bar_or_a_dock_on_the_other_one_does_not_keep_them_off_it() {
        // The laptop with the bar under a screen that is recorded.
        let (over, laptop) = (Rect::new(0, 0, 1920, 1080), Rect::new(0, 1112, 1920, 1048));
        assert_eq!(spot(over, PILL, &[over, laptop]), (0, 1112));
        assert_eq!(spot(Rect::new(10, 10, 1900, 1060), PILL, &[over, laptop]), (10, 1112));
        // And over one, with its dock at the foot.
        let (laptop, under) = (Rect::new(0, 32, 1920, 968), Rect::new(0, 1080, 1920, 1080));
        assert_eq!(spot(under, PILL, &[under, laptop]), (0, 956));
        // A dock on the left of the one on the right, and on the right of the one on the left.
        let beside = Rect::new(1992, 32, 1848, 1048);
        assert_eq!(spot(over, PILL, &[over, beside]), (1992, 1036));
        let beside = Rect::new(-1920, 32, 1848, 1048);
        assert_eq!(spot(over, PILL, &[over, beside]), (-232, 1036));
    }

    #[test]
    fn a_side_with_less_than_the_gap_comes_after_one_with_all_of_it() {
        // Under it there are 46 pixels: the controls fit, with 2 between them and the area.
        assert_eq!(spot(Rect::new(300, 200, 600, 834), PILL, &[PANEL]), (300, 148));
        assert_eq!(spot(Rect::new(0, 32, 1920, 1002), PILL, &[PANEL]), (0, 1036));
        // Rather than on the other screen.
        assert_eq!(spot(Rect::new(0, 32, 1920, 1002), PILL, &[PANEL, TALLER]), (0, 1036));
    }

    #[test]
    fn all_there_is_has_them_in_its_corner() {
        assert_eq!(spot(Rect::new(0, 0, 1920, 1080), PILL, &[PANEL]), (0, 1036));
        assert_eq!(spot(Rect::new(40, 50, 1800, 1000), PILL, &[PANEL]), (40, 1036));
        // And is where it was when nobody can say what there is.
        assert_eq!(spot(Rect::new(40, 50, 1800, 1000), PILL, &[]), (40, 1058));
    }

    #[test]
    fn wherever_they_go_all_of_them_shows() {
        for x in (0..4400).step_by(37) {
            for y in (0..1400).step_by(53) {
                for size in [(1, 1), (160, 60), (900, 700), (1900, 1040)] {
                    let rect = Rect::new(x, y, size.0, size.1);
                    let areas = if x < 1920 { [PANEL, TALLER] } else { [TALLER, PANEL] };
                    let (px, py) = spot(rect, PILL, &areas);
                    let there = Rect::new(px, py, PILL.0, PILL.1);
                    let whole = i64::from(PILL.0) * i64::from(PILL.1);
                    assert!(
                        areas.iter().any(|area| there.overlap_area(*area) == whole),
                        "{rect:?}"
                    );
                    // And is off the recording, unless that has all of its own screen.
                    let own = areas[0];
                    let beside = rect.overlap_area(own) < i64::from(own.width) * 900;
                    assert!(!beside || there.overlap_area(rect) == 0, "{rect:?}");
                }
            }
        }
    }
}
