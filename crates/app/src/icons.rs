// SPDX-License-Identifier: GPL-3.0-or-later

//! Keeps the icons the app's widgets show, for as long as it runs, so that GTK's icon cache
//! cannot crash it.
//!
//! GTK's icon cache holds an icon weakly but for the last hundred asked for, and a widget
//! that shows one has it loaded on a thread. When that thread is the last to let go of it, a
//! lookup on the main loop can find it in the cache half gone, and GTK 4.22 (its main branch
//! too) then goes through the null it gets back: a segmentation fault in
//! `icon_cache_lookup`, which takes every card, pin and unsaved mark with it. The editor
//! asks for more icons than any other window and drops them again within milliseconds. An
//! icon somebody holds is never let go of last by the thread.
//!
//! The thread lets go of more than its own icon: loading one moves it to the front of the
//! last hundred, and whatever falls off the end is let go of there. So an icon asked for and
//! dropped is at risk too, although no widget ever had it loaded on a thread.
//!
//! This can go once GTK checks that null.
//!
//! What is held: every icon in an app window when it is shown, or its scale changes; the
//! app's own, which GTK asks for each time a window is realized; and whatever [`hold`],
//! [`hold_named`] and [`keep`] are called on. What is not: an icon a later widget shows that
//! none of these were called on, the icons GTK draws for itself from a style sheet, and the
//! ones it loads again after the icon theme changes. They are as they were before.

use std::cell::RefCell;
use std::collections::HashSet;
use std::mem::ManuallyDrop;

use gtk::prelude::*;
use gtk::{IconLookupFlags, IconPaintable, IconSize, IconTheme, gio};

thread_local! {
    /// Never dropped, so that nothing is let go of, on any thread, as the app ends. It stays
    /// small: a lookup of an icon already held answers with the same object.
    static HELD: ManuallyDrop<RefCell<HashSet<IconPaintable>>> = ManuallyDrop::default();
}

/// Holds the icons of every window of the app, from when it is first shown.
pub fn register(app: &adw::Application) {
    app.connect_window_added(|_, window| {
        window.connect_map(shown);
        // Another monitor's scale is another set of icons.
        window.connect_scale_factor_notify(shown);
    });
}

/// Holds what a window that is shown has of the theme's: its widgets' icons and its own.
fn shown(window: &gtk::Window) {
    hold(window);
    hold_window_icon(window);
}

/// The icon GTK asks the theme for each time a window is realized, to give the compositor
/// the window's own: the app's, at each size the theme has it, and 48 for a drawing. It
/// keeps none of them.
fn hold_window_icon(window: &gtk::Window) {
    let name = window
        .icon_name()
        .or_else(gtk::Window::default_icon_name)
        .or_else(|| window.application()?.application_id());
    let Some(name) = name else { return };
    let theme = IconTheme::for_display(&WidgetExt::display(window));
    for size in theme.icon_sizes(&name) {
        let size = if size == -1 { 48 } else { size };
        let (scale, way) = (window.scale_factor(), window.direction());
        keep(theme.lookup_icon(&name, &[], size, scale, way, IconLookupFlags::empty()));
    }
}

/// Holds an icon the app asked the theme for itself.
pub fn keep(icon: IconPaintable) {
    HELD.with(|all| all.borrow_mut().insert(icon));
}

/// Holds every icon that `root` and the widgets in it show by name, popovers included. The
/// lookup is the one GTK's own widgets make, so what is held is the icon they have.
pub fn hold(root: &impl IsA<gtk::Widget>) {
    walk(root.upcast_ref(), &mut |image| {
        let Some(icon) = icon_of(image) else { return };
        look_up(image.upcast_ref(), &icon, size_of(image));
    });
}

/// The same for a dialog, and again whenever the scale it is drawn at changes. One without a
/// parent stands in a window of its own, which is none of the application's, and [`register`]
/// does not hear of it.
pub fn hold_dialog(dialog: &impl IsA<gtk::Widget>) {
    hold(dialog);
    dialog.connect_scale_factor_notify(hold);
}

/// Holds `names` as a button or a row of `widget` draws them, for icons that a widget takes
/// after it was shown: a button that changes its picture, rows that are built again. A
/// lookup a name, and no walk.
pub fn hold_named(widget: &impl IsA<gtk::Widget>, names: &[&str]) {
    for name in names {
        look_up(widget.upcast_ref(), &gio::ThemedIcon::new(name), 16);
    }
}

fn look_up(widget: &gtk::Widget, icon: &gio::ThemedIcon, size: i32) {
    let theme = IconTheme::for_display(&widget.display());
    let (scale, way) = (widget.scale_factor(), widget.direction());
    // Both ways a widget asks: with `PRELOAD` when it has the icon loaded on a thread as its
    // style is worked out, and without when it loads it as it first draws. The flag is part
    // of what the cache knows an icon by, so the two are two objects. The one without is
    // not loaded for being held.
    for flags in [IconLookupFlags::PRELOAD, IconLookupFlags::empty()] {
        keep(theme.lookup_by_gicon(icon, size, scale, way, flags));
    }
}

/// The themed icon an image shows. A picture from a file is none: the cache does not hold
/// those, and each lookup of one is a new object.
fn icon_of(image: &gtk::Image) -> Option<gio::ThemedIcon> {
    if let Some(name) = image.icon_name() {
        return Some(if image.uses_fallback() {
            gio::ThemedIcon::with_default_fallbacks(&name)
        } else {
            gio::ThemedIcon::new(&name)
        });
    }
    image.gicon()?.downcast().ok()
}

/// The size GTK asks the theme for: the pixel size, or the icon size's. A style sheet can say
/// otherwise for an icon without a pixel size, and libadwaita's does for a status page's own.
fn size_of(image: &gtk::Image) -> i32 {
    let page = image.ancestor(adw::StatusPage::static_type()).and_downcast::<adw::StatusPage>();
    let heads_a_page = page.is_some_and(|page| page.icon_name() == image.icon_name());
    match image.pixel_size() {
        -1 if heads_a_page => 128,
        -1 if image.icon_size() == IconSize::Large => 32,
        -1 => 16,
        size => size,
    }
}

fn walk(widget: &gtk::Widget, found: &mut impl FnMut(&gtk::Image)) {
    if let Some(image) = widget.downcast_ref::<gtk::Image>() {
        found(image);
    }
    let mut child = widget.first_child();
    while let Some(next) = child {
        walk(&next, found);
        child = next.next_sibling();
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    /// What the walk would look up in `root`.
    fn shown(root: &impl IsA<gtk::Widget>) -> Vec<(String, i32)> {
        let mut found = Vec::new();
        walk(root.upcast_ref(), &mut |image| {
            if let Some(icon) = icon_of(image) {
                let name = icon.names().first().map(ToString::to_string).unwrap_or_default();
                found.push((name, size_of(image)));
            }
        });
        found
    }

    #[gtk::test]
    #[ignore = "shows icons, which needs a display"]
    fn an_icon_is_found_wherever_a_widget_keeps_it_at_the_size_it_is_drawn() {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        root.append(&gtk::Button::from_icon_name("list-add-symbolic"));
        let large = gtk::Image::from_icon_name("edit-undo-symbolic");
        large.set_icon_size(IconSize::Large);
        root.append(&large);
        let sized = gtk::Image::from_gicon(&gio::ThemedIcon::new("edit-redo-symbolic"));
        sized.set_pixel_size(34);
        root.append(&sized);
        // Neither is in the theme's cache.
        root.append(&gtk::Image::from_gicon(&gio::FileIcon::new(&gio::File::for_path("a.png"))));
        root.append(&gtk::Image::new());
        // A popover is its button's child, and its rows' pictures are shown too.
        let menu = gtk::MenuButton::new();
        let row = gtk::Image::from_icon_name("view-reveal-symbolic");
        menu.set_popover(Some(&gtk::Popover::builder().child(&row).build()));
        root.append(&menu);
        let found = shown(&root);
        for wanted in [
            ("list-add-symbolic", 16),
            ("edit-undo-symbolic", 32),
            ("edit-redo-symbolic", 34),
            ("view-reveal-symbolic", 16),
        ] {
            assert!(found.contains(&(wanted.0.to_owned(), wanted.1)), "{wanted:?} in {found:?}");
        }
        assert!(!found.iter().any(|(name, _)| name == "a.png"), "{found:?}");
    }

    #[gtk::test]
    #[ignore = "shows icons, which needs a display"]
    fn a_status_pages_icon_is_held_at_the_size_the_style_sheet_gives_it() {
        adw::init().expect("libadwaita");
        let inside = gtk::Button::from_icon_name("list-add-symbolic");
        let page = adw::StatusPage::builder().icon_name("edit-find-symbolic").child(&inside);
        let page = page.build();
        assert_eq!(
            shown(&page),
            [("edit-find-symbolic".to_owned(), 128), ("list-add-symbolic".to_owned(), 16)]
        );
        // What the style sheet says, of the picture itself.
        walk(page.upcast_ref(), &mut |image| {
            let wide = image.measure(gtk::Orientation::Horizontal, -1).1;
            assert_eq!(wide, size_of(image), "{:?}", image.icon_name());
        });
    }

    #[gtk::test]
    #[ignore = "shows icons, which needs a display"]
    fn what_is_held_is_the_icon_the_theme_answers_with() {
        let button = gtk::Button::from_icon_name("go-previous-symbolic");
        hold(&button);
        hold_named(&button, &["go-next-symbolic"]);
        let theme = IconTheme::for_display(&button.display());
        for name in ["go-previous-symbolic", "go-next-symbolic"] {
            for flags in [IconLookupFlags::PRELOAD, IconLookupFlags::empty()] {
                let icon = gio::ThemedIcon::new(name);
                let (scale, way) = (button.scale_factor(), button.direction());
                let again = theme.lookup_by_gicon(&icon, 16, scale, way, flags);
                assert!(HELD.with(|held| held.borrow().contains(&again)), "{name} {flags:?}");
            }
        }
    }

    #[gtk::test]
    #[ignore = "shows icons, which needs a display"]
    fn a_windows_own_icon_is_held_at_each_size_the_theme_has_it() {
        let window = gtk::Window::new();
        window.set_icon_name(Some("folder"));
        hold_window_icon(&window);
        let theme = IconTheme::for_display(&WidgetExt::display(&window));
        let sizes = theme.icon_sizes("folder");
        assert!(!sizes.is_empty());
        for size in sizes {
            let size = if size == -1 { 48 } else { size };
            let (scale, way) = (window.scale_factor(), window.direction());
            let again =
                theme.lookup_icon("folder", &[], size, scale, way, IconLookupFlags::empty());
            assert!(HELD.with(|held| held.borrow().contains(&again)), "{size}");
        }
        window.destroy();
    }
}
