//! Preferences editor for the saved patterns (`[[patterns.saved]]`): edit,
//! remove, reorder and add. The same list is managed from the pattern dialog.

use std::{cell::RefCell, rc::Rc};

use gtk::prelude::*;
use lcmd_core::removal::{self, Removed};
use lcmd_core::{PatternKind, SavedPattern};

use crate::i18n::{Fill, gettext, pgettext};
use crate::window::LcmdWindow;
use crate::window::removal::{focus_nth, on_undone};

const KEY: &str = "patterns.saved";
const REMOVE: &str = "saved-pattern-remove";

/// Builds the editor; the caller adds it to a preferences group.
pub(crate) fn build_editor(window: &LcmdWindow) -> gtk::Box {
    let editor = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let state = Rc::new(State {
        window: window.downgrade(),
        editor: editor.downgrade(),
        pending_new: RefCell::new(false),
    });
    state.rebuild();
    let (weak_window, weak_state) = (window.downgrade(), Rc::downgrade(&state));
    on_undone(move |undone_in, removal, restored| {
        // The rows hold the state: it goes with them.
        let Some(state) = weak_state.upgrade() else {
            return false;
        };
        if matches!(removal.item, Removed::SavedPattern(_)) {
            state.rebuild();
            if weak_window.upgrade().as_ref() == Some(undone_in)
                && let Some(editor) = state.editor.upgrade()
            {
                focus_nth(&editor, REMOVE, restored.index);
            }
        }
        true
    });
    editor
}

struct State {
    window: glib::WeakRef<LcmdWindow>,
    /// Weak: the handlers of its rows hold this.
    editor: glib::WeakRef<gtk::Box>,
    pending_new: RefCell<bool>,
}

impl State {
    fn saved(&self) -> Vec<SavedPattern> {
        self.window
            .upgrade()
            .map(|window| window.config_snapshot().patterns.saved)
            .unwrap_or_default()
    }

    /// Persists `saved` and rebuilds the rows.
    fn store(self: &Rc<Self>, saved: &[SavedPattern]) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if let Err(error) = window.save_config_setting(KEY, &saved.to_vec()) {
            window.show_setting_error(&error);
            return;
        }
        self.rebuild();
    }

    fn rebuild(self: &Rc<Self>) {
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        while let Some(child) = editor.first_child() {
            editor.remove(&child);
        }
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.add_css_class("boxed-list");
        let saved = self.saved();
        for (index, item) in saved.iter().enumerate() {
            list.append(&self.row(Some(index), item, saved.len()));
        }
        if *self.pending_new.borrow() {
            list.append(&self.row(None, &SavedPattern::default(), saved.len()));
        }
        if list.first_child().is_some() {
            editor.append(&list);
        }
        let add = gtk::Button::with_label(&gettext("Add pattern"));
        add.set_widget_name("saved-pattern-add");
        add.set_sensitive(!*self.pending_new.borrow());
        let state = self.clone();
        add.connect_clicked(move |_| {
            *state.pending_new.borrow_mut() = true;
            state.rebuild();
        });
        editor.append(&add);
    }

    #[allow(clippy::too_many_lines)]
    fn row(
        self: &Rc<Self>,
        index: Option<usize>,
        item: &SavedPattern,
        count: usize,
    ) -> gtk::ListBoxRow {
        let name = gtk::Entry::builder()
            .placeholder_text(pgettext("placeholder of the saved pattern name", "Name"))
            .text(&item.name)
            .hexpand(true)
            .build();
        let text = gtk::Entry::builder()
            .placeholder_text(gettext("Pattern"))
            .text(&item.text)
            .hexpand(true)
            .build();
        let kind = gtk::DropDown::from_strings(&[
            &pgettext("pattern kind", "Glob"),
            &pgettext("pattern kind", "Regex"),
        ]);
        kind.set_selected(u32::from(item.kind == PatternKind::Regex));
        let case = gtk::CheckButton::with_label(&gettext("Case sensitive"));
        case.set_active(item.case_sensitive);
        // Two lines keep the row narrow: name, kind and case; then the pattern
        // and its buttons.
        let first = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        first.append(&name);
        first.append(&kind);
        first.append(&case);
        let second = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        second.append(&text);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        content.set_margin_top(8);
        content.set_margin_bottom(8);
        content.set_margin_start(8);
        content.set_margin_end(8);
        content.append(&first);
        content.append(&second);
        let row = gtk::ListBoxRow::new();
        row.set_activatable(false);
        row.set_child(Some(&content));
        crate::a11y::name_controls(content.upcast_ref());
        let button = |label: &str, tooltip: &str| {
            let button = gtk::Button::with_label(label);
            button.add_css_class("flat");
            button.set_tooltip_text(Some(tooltip));
            button
        };
        let save = button(&gettext("Save"), &gettext("Save saved pattern"));
        let remove = button(&gettext("Remove"), &gettext("Delete saved pattern"));
        if let Some(index) = index {
            let up = button("\u{2191}", &gettext("Move saved pattern up"));
            up.set_widget_name("saved-pattern-up");
            up.set_sensitive(index > 0);
            let down = button("\u{2193}", &gettext("Move saved pattern down"));
            down.set_widget_name("saved-pattern-down");
            down.set_sensitive(index + 1 < count);
            for (widget, offset) in [(&up, -1_isize), (&down, 1)] {
                let state = self.clone();
                widget.connect_clicked(move |_| {
                    let mut saved = state.saved();
                    let target = index
                        .checked_add_signed(offset)
                        .filter(|t| *t < saved.len());
                    if let Some(target) = target {
                        saved.swap(index, target);
                        state.store(&saved);
                    }
                });
                second.append(widget);
            }
        }
        second.append(&save);
        second.append(&remove);
        // Stable names for GUI tests.
        name.set_widget_name("saved-pattern-name");
        text.set_widget_name("saved-pattern-text");
        kind.set_widget_name("saved-pattern-kind");
        crate::a11y::label(&kind, &gettext("Pattern type"));
        save.set_widget_name("saved-pattern-save");
        remove.set_widget_name(REMOVE);

        let state = self.clone();
        let (name_w, text_w, kind_w, case_w) = (name.clone(), text.clone(), kind, case);
        save.connect_clicked(move |_| {
            let Some(window) = state.window.upgrade() else {
                return;
            };
            let candidate = SavedPattern {
                name: name_w.text().trim().to_owned(),
                kind: if kind_w.selected() == 1 {
                    PatternKind::Regex
                } else {
                    PatternKind::Glob
                },
                text: text_w.text().to_string(),
                case_sensitive: case_w.is_active(),
            };
            name_w.set_css_classes(&[]);
            text_w.set_css_classes(&[]);
            if candidate.name.is_empty() {
                name_w.add_css_class("error");
                window.show_setting_error(&gettext("A saved pattern needs a name."));
                return;
            }
            if candidate.text.trim().is_empty() {
                text_w.add_css_class("error");
                window.show_setting_error(&gettext("A saved pattern needs pattern text."));
                return;
            }
            if let Err(error) = candidate.pattern().compile() {
                text_w.add_css_class("error");
                window.show_setting_error(
                    // Translators: {error} is the reason the pattern is invalid.
                    &gettext("Invalid pattern: {error}").fill(&[("error", &error)]),
                );
                return;
            }
            let mut saved = state.saved();
            match index {
                Some(index) if index < saved.len() => saved[index] = candidate,
                Some(_) => {
                    window.show_setting_error(&gettext("The saved pattern no longer exists."));
                    return;
                }
                None => saved.push(candidate),
            }
            *state.pending_new.borrow_mut() = false;
            state.store(&saved);
        });

        let state = self.clone();
        remove.connect_clicked(move |_| {
            if let Some(index) = index {
                let Some(window) = state.window.upgrade() else {
                    return;
                };
                let removed = window
                    .remove_entry(None, |config| removal::remove_saved_pattern(config, index));
                if let Some(index) = removed {
                    state.rebuild();
                    if let Some(editor) = state.editor.upgrade()
                        && !focus_nth(&editor, REMOVE, index)
                    {
                        focus_nth(&editor, "saved-pattern-add", 0);
                    }
                }
            } else {
                *state.pending_new.borrow_mut() = false;
                state.rebuild();
            }
        });
        row
    }
}
