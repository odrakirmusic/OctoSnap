// SPDX-License-Identifier: GPL-3.0-or-later

//! `spec/13` #8's canvas context menu [P]: a right-click opens, at the pointer, what can be
//! done to what is under it. The frequent actions on an object otherwise sit across the
//! window, in the title bar and the bottom bar -- up to the height of a maximised window
//! away from the object they act on.
//!
//! Each entry shows its shortcut, so the menu also teaches the keys (`spec/13` #3). The
//! object's colour and size are not repeated here: the options row already follows the
//! selection (D56).
//!
//! It is also where an object is locked and unlocked (D162). A locked object takes no left
//! click at all, so the right-click is the one thing that still finds it: on a locked
//! object the menu offers only Unlock.

use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use octosnap_scene::{ObjectKind, Point};
use tracing::info;

use super::window::Editor;

/// One entry: its label, its action in the `canvas` group (or, with a dot, the action as
/// named), and the shortcut shown beside it.
type Entry = (&'static str, &'static str, Option<&'static str>);

impl Editor {
    /// The secondary button, on its own controller as the double-click is: the drag takes
    /// only the primary one. Shift+F10 and the Menu key open the same menu at the
    /// selection, for a keyboard.
    pub(super) fn wire_context_menu(self: &Rc<Self>) {
        let click = gtk::GestureClick::new();
        click.set_button(gdk::BUTTON_SECONDARY);
        let editor = Rc::downgrade(self);
        click.connect_pressed(move |gesture, _, x, y| {
            let Some(editor) = editor.upgrade() else { return };
            gesture.set_state(gtk::EventSequenceState::Claimed);
            editor.open_context_menu(x, y, true);
        });
        self.canvas.add_controller(click);
    }

    /// The menu from the keyboard: at the middle of the first selected object, or of the
    /// canvas when nothing is selected.
    pub(super) fn open_context_menu_at_selection(self: &Rc<Self>) {
        let first = self.canvas.selection().first().copied();
        let centre = first.and_then(|id| self.canvas.scene()?.get(id).map(|o| o.bounds()));
        let (x, y) = match centre {
            Some(b) => self.canvas.to_widget(Point::new(b.x + b.width / 2.0, b.y + b.height / 2.0)),
            None => (f64::from(self.canvas.width()) / 2.0, f64::from(self.canvas.height()) / 2.0),
        };
        self.open_context_menu(x, y, false);
    }

    /// `x` and `y` in the canvas's widget pixels. With `pick`, what is under the pointer
    /// becomes the selection first, unless it is already part of it: a right-click on one
    /// of three selected objects acts on all three, as it does in a file manager.
    fn open_context_menu(self: &Rc<Self>, x: f64, y: f64, pick: bool) {
        // A right-click away from a label being typed ends it, as a left one does (D198).
        if pick && self.text_editing() {
            self.finish_text_edit(false);
            return;
        }
        if self.cropping() || self.typing() {
            return;
        }
        let Some(scene) = self.canvas.scene() else { return };
        let at = self.canvas.to_document(x, y);
        // `ANN-27`'s live text has the picture's words under the pointer, not objects.
        let live = self.live_text_on();
        // The locked object the pointer is on, when it is the visible thing there.
        let mut locked = None;
        if pick && !live {
            match self.object_at_any(&scene, at) {
                Some(id) if scene.get(id).is_some_and(|o| o.locked) => {
                    locked = Some(id);
                    self.canvas.set_selection(Vec::new());
                }
                Some(id) if !self.canvas.selection().contains(&id) => {
                    self.canvas.set_selection(vec![id])
                }
                Some(_) => {}
                // A right-click off the selection leaves it, as a left one does, and
                // that is all it does: the menu it would have opened is the canvas's,
                // which the user was not asking for (D197). With nothing selected it
                // opens as it always has.
                None if !self.canvas.selection().is_empty() => {
                    self.canvas.set_selection(Vec::new());
                    return;
                }
                None => {}
            }
        }
        let selection = self.canvas.selection();

        let sections: Vec<Vec<Entry>> = if live {
            let mut sections = Vec::new();
            let link = if pick { self.live_link_at(at) } else { None };
            if let Some(link) = link {
                let open =
                    if link.starts_with("mailto:") { "Write an E-mail" } else { "Open Link" };
                sections.push(vec![(open, "open-link", None)]);
            }
            // With no words selected, Ctrl+C copies the picture, as it does without the mode.
            let copy = if self.live_has_selection() { "Copy Text" } else { "Copy Image" };
            sections.push(vec![
                (copy, "copy", Some("<Control>c")),
                ("Select All Text", "select-all", Some("<Control>a")),
            ]);
            // The switch, shown checked: choosing it turns the mode off (D180).
            sections.push(vec![(
                "Select Text in the Picture",
                "win.live-text",
                Some("<Control><Shift>t"),
            )]);
            sections
        } else if locked.is_some() {
            vec![vec![("Unlock", "unlock", None)]]
        } else if selection.is_empty() {
            let mut sections = vec![
                vec![
                    ("Paste", "paste", Some("<Control>v")),
                    ("Select All", "select-all", Some("<Control>a")),
                ],
                vec![("Copy Image", "copy", Some("<Control>c"))],
                // The whole picture's, so with nothing selected (`ANN-26`, D178), and the
                // picture's words, to select and copy (`ANN-27`, D180).
                vec![
                    ("Redact Sensitive Info", "win.auto-redact", None),
                    ("Select Text in the Picture", "win.live-text", Some("<Control><Shift>t")),
                ],
                // Where the keys are listed, and the key to them (`SYS-12`, D179).
                vec![("Keyboard Shortcuts", "app.shortcuts", Some(crate::shortcuts_dialog::ACCEL))],
            ];
            if !self.locked_objects().is_empty() {
                sections.push(vec![("Unlock All", "unlock-all", None)]);
            }
            sections
        } else {
            // One text object or one counter: its words or its number, in place, and its
            // pointer (`ANN-29`, D182).
            let one = match selection.as_slice() {
                [id] => scene.get(*id),
                _ => None,
            };
            let pointer = if one.and_then(octosnap_scene::Object::tail).is_some() {
                "Remove Pointer"
            } else {
                "Add Pointer"
            };
            let mut sections = Vec::new();
            match one.map(octosnap_scene::Object::kind) {
                Some(ObjectKind::Text) => {
                    sections.push(vec![("Edit Text", "edit", None), (pointer, "pointer", None)])
                }
                Some(ObjectKind::Counter) => {
                    sections.push(vec![("Edit Number", "edit", None), (pointer, "pointer", None)])
                }
                _ => {}
            }
            sections.push(vec![
                ("Cut", "cut", Some("<Control>x")),
                ("Copy", "copy", Some("<Control>c")),
                ("Duplicate", "duplicate", Some("<Control>d")),
            ]);
            sections.push(vec![
                // To the very front and back, which is what the keys do: `reorder_selection`
                // takes the selection past every other object, not one step (D136).
                ("Bring to Front", "forward", Some("<Control>bracketright")),
                ("Send to Back", "backward", Some("<Control>bracketleft")),
            ]);
            sections.push(vec![("Lock", "lock", None), ("Delete", "delete", Some("Delete"))]);
            sections
        };

        let menu = gio::Menu::new();
        for section in &sections {
            let part = gio::Menu::new();
            for (label, action, accel) in section {
                let action = if action.contains('.') {
                    (*action).to_owned()
                } else {
                    format!("canvas.{action}")
                };
                let item = gio::MenuItem::new(Some(label), Some(&action));
                if let Some(accel) = accel {
                    item.set_attribute_value("accel", Some(&accel.to_variant()));
                }
                part.append_item(&item);
            }
            menu.append_section(None, &part);
        }

        type Run = Box<dyn Fn(&Rc<Editor>)>;
        let runs: [(&str, Run); 14] = [
            ("lock", Box::new(Editor::lock_selection)),
            (
                "unlock",
                Box::new(move |e: &Rc<Editor>| e.unlock(&locked.into_iter().collect::<Vec<_>>())),
            ),
            ("unlock-all", Box::new(Editor::unlock_all)),
            ("paste", Box::new(Editor::paste_shortcut)),
            ("select-all", Box::new(Editor::select_all)),
            ("copy", Box::new(Editor::copy_shortcut)),
            ("cut", Box::new(Editor::cut_shortcut)),
            ("duplicate", Box::new(Editor::duplicate_selection)),
            ("forward", Box::new(|e: &Rc<Editor>| e.reorder_selection(true))),
            ("backward", Box::new(|e: &Rc<Editor>| e.reorder_selection(false))),
            ("delete", Box::new(Editor::delete_selection)),
            ("pointer", Box::new(Editor::toggle_pointer)),
            ("open-link", Box::new(move |e: &Rc<Editor>| e.live_open_link_at(at))),
            (
                "edit",
                Box::new(move |e: &Rc<Editor>| {
                    let _ = e.edit_text_under(at) || e.edit_counter_under(at);
                }),
            ),
        ];
        let group = gio::SimpleActionGroup::new();
        for (name, run) in runs {
            let action = gio::SimpleAction::new(name, None);
            let editor = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(editor) = editor.upgrade() {
                    info!(action = name, "canvas context menu");
                    run(&editor);
                }
            });
            group.add_action(&action);
        }

        // Parented to the canvas's parent, an `Overlay`, as the counter's popover is: the
        // canvas sizes its own children and would have to present each popover by hand.
        let host: gtk::Widget =
            self.canvas.parent().unwrap_or_else(|| self.canvas.clone().upcast());
        host.insert_action_group("canvas", Some(&group));
        let (hx, hy) = self
            .canvas
            .compute_point(&host, &gtk::graphene::Point::new(x as f32, y as f32))
            .map_or((x, y), |p| (f64::from(p.x()), f64::from(p.y())));
        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        popover.set_parent(&host);
        popover.set_has_arrow(false);
        #[allow(clippy::cast_possible_truncation)]
        popover.set_pointing_to(Some(&gdk::Rectangle::new(hx as i32, hy as i32, 1, 1)));
        let editor = Rc::downgrade(self);
        popover.connect_closed(move |popover| {
            // On the next turn, so the entry it closed for has run whatever order GTK does
            // the two in: the entry finds its action through this parent.
            let (popover, editor) = (popover.clone(), editor.clone());
            glib::idle_add_local_once(move || {
                popover.unparent();
                if let Some(editor) = editor.upgrade() {
                    editor.take_the_keyboard_back();
                }
            });
        });
        popover.popup();
        info!(selected = selection.len(), "canvas context menu opened");
    }
}
