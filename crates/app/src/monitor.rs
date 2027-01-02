// SPDX-License-Identifier: GPL-3.0-or-later

//! How large a monitor is in the app's own pixels (D226).
//!
//! GDK gives a monitor the size it has on the compositor's stage. In Mutter's logical layout a
//! pixel of the stage is one of the app's. In its other one, which GNOME 46 to 49 have with
//! fractional scaling off, a monitor at 200 % is twice as large there as the windows on it see
//! it: a long scrolling capture was pinned at a size that fitted that, and hung half off the
//! screen. GDK has nothing to tell the two apart by. Its scale factor is its scale rounded up,
//! and it works that out from the mode without turning it, so a monitor turned upright at 100 %
//! has 1.6 and 2. The extension does know, and gives the monitors in the app's pixels, so its
//! last word is kept here.

use std::cell::RefCell;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use octosnap_core::protocol::{SHELL_BUS_NAME, SHELL_INTERFACE, SHELL_OBJECT_PATH};
use octosnap_core::{Monitor, Rect};
use octosnap_shell::{GnomeExtensionBridge, ShellBridge};
use tracing::debug;

thread_local! {
    /// The monitors in the app's pixels, as the extension had them when it was last asked.
    static KNOWN: RefCell<Vec<Rect>> = const { RefCell::new(Vec::new()) };
    /// What [`follow`] has the extension's signal by.
    static FOLLOWED: RefCell<Option<gio::SignalSubscription>> = const { RefCell::new(None) };
}

/// Keeps what the extension says of the monitors, for [`rect_of`]. It is asked when it appears,
/// when it says that they changed ([`follow`]), and whenever the stack of cards moves, so after
/// every capture that leaves one.
pub fn keep(monitors: &[Monitor]) {
    KNOWN.set(monitors.iter().map(|monitor| monitor.geometry).collect());
}

/// Asks the extension again whenever it says that the monitors changed. GDK alone is no help in
/// that: in the layout above a monitor that goes from 200 to 100 % keeps its size on the stage,
/// and its scale to GDK was 1 already, so GDK notifies nothing, and what was kept of it would go
/// on fitting. It is listened to as well, for the extension of 0.1.18 and before, which an
/// update leaves running until the next login and which says nothing.
pub fn follow(connection: &gio::DBusConnection) {
    let bridge = GnomeExtensionBridge::from_connection(connection.clone());
    let ask = move || {
        let bridge = bridge.clone();
        glib::spawn_future_local(async move {
            match bridge.monitors().await {
                Ok(monitors) => {
                    debug!(count = monitors.len(), "the monitors changed");
                    keep(&monitors);
                }
                Err(e) => debug!("could not read the monitors after they changed: {e}"),
            }
        });
    };
    if let Some(display) = gdk::Display::default() {
        let listen = {
            let ask = ask.clone();
            move |monitors: &gio::ListModel, from: u32, count: u32| {
                for monitor in (from..from + count).filter_map(|nth| monitors.item(nth)) {
                    let Ok(monitor) = monitor.downcast::<gdk::Monitor>() else { continue };
                    let ask = ask.clone();
                    monitor.connect_geometry_notify(move |_| ask());
                }
            }
        };
        let monitors = display.monitors();
        listen(&monitors, 0, monitors.n_items());
        let ask = ask.clone();
        monitors.connect_items_changed(move |monitors, from, _, added| {
            listen(monitors, from, added);
            ask();
        });
    }
    let subscription = connection.subscribe_to_signal(
        Some(SHELL_BUS_NAME),
        Some(SHELL_INTERFACE),
        Some("MonitorsChanged"),
        Some(SHELL_OBJECT_PATH),
        None,
        gio::DBusSignalFlags::NONE,
        move |_| ask(),
    );
    FOLLOWED.set(Some(subscription));
}

/// A monitor in the app's pixels: as the extension last gave it, and as GDK does when the
/// extension has said nothing yet, or GDK has it at a size by now that this does not fit.
pub fn rect_of(monitor: &gdk::Monitor) -> Rect {
    let g = monitor.geometry();
    KNOWN.with_borrow(|known| own_rect(Rect::new(g.x(), g.y(), g.width(), g.height()), known))
}

/// A monitor has one corner in both pixels, and is a whole number of times as large on the
/// stage. What is not is of another layout, one just giving way to the other.
fn own_rect(stage: Rect, known: &[Rect]) -> Rect {
    known
        .iter()
        .copied()
        .find(|own| (own.x, own.y) == (stage.x, stage.y) && whole_times(stage, *own))
        .unwrap_or(stage)
}

/// Whether `stage` is `own` a whole number of times each way, give or take the pixel a side
/// that does not divide was rounded to.
fn whole_times(stage: Rect, own: Rect) -> bool {
    if own.width <= 0 || own.height <= 0 || stage.width < own.width {
        return false;
    }
    let unit = (f64::from(stage.width) / f64::from(own.width)).round();
    let near = |stage: i32, own: i32| (f64::from(own) * unit - f64::from(stage)).abs() < unit;
    near(stage.width, own.width) && near(stage.height, own.height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_the_logical_layout_a_monitor_is_as_large_as_gdk_says() {
        // 1920x1200 at 125 %, and one of the same turned upright at 100 %.
        let both = [Rect::new(0, 0, 1536, 960), Rect::new(1536, 0, 1200, 1920)];
        assert_eq!(both.map(|stage| own_rect(stage, &both)), both);
    }

    #[test]
    fn in_the_physical_layout_it_is_its_scale_smaller() {
        // 200 % beside 100 %, and 200 % turned upright below them.
        let stage = [
            Rect::new(0, 0, 3840, 2400),
            Rect::new(3840, 0, 2560, 1440),
            Rect::new(0, 2400, 2400, 3840),
        ];
        let known = [
            Rect::new(3840, 0, 2560, 1440),
            Rect::new(0, 2400, 1200, 1920),
            Rect::new(0, 0, 1920, 1200),
        ];
        assert_eq!(stage.map(|stage| own_rect(stage, &known)), [known[2], known[0], known[1]]);
        // A height that does not divide by three.
        let odd = Rect::new(0, 0, 752, 501);
        assert_eq!(own_rect(Rect::new(0, 0, 2256, 1504), &[odd]), odd);
    }

    #[test]
    fn a_word_that_no_longer_fits_is_not_used() {
        let known = [Rect::new(0, 0, 1920, 1200)];
        // The user has chosen 125 % since, which GDK knows first.
        let now = Rect::new(0, 0, 3072, 1920);
        assert_eq!(own_rect(now, &known), now);
        assert_eq!(own_rect(now, &[]), now);
    }

    #[test]
    fn whichever_hears_of_a_change_first_the_end_is_the_same() {
        // A larger mode at 200 % in the physical layout, where GDK may have either by the time
        // the extension has answered. A pair made at that moment stayed the wrong one.
        let (was, is) = (Rect::new(0, 0, 1920, 1200), Rect::new(0, 0, 3840, 2400));
        let known = [Rect::new(0, 0, 1920, 1200)];
        assert_eq!(own_rect(was, &known), known[0]);
        assert_eq!(own_rect(is, &known), known[0]);
        // And from 200 to 100 %, which only the extension tells.
        assert_eq!(own_rect(is, &[is]), is);
    }

    #[test]
    fn two_sizes_of_two_layouts_are_no_pair() {
        let at = |width, height| Rect::new(0, 0, width, height);
        let stage = at(1920, 1200);
        for own in [at(1536, 960), at(3840, 2400), at(0, 0), Rect::new(1920, 0, 1920, 1200)] {
            assert_eq!(own_rect(stage, &[own]), stage, "{own:?}");
        }
    }
}
