//! Shift+F5, "Copy here": copies the marked items (or the cursor item) into the
//! folder they are in, under a new name. One item gets a name field, several
//! a name mask (`*_copy.*`, see `lcmd_core::ops::name_mask`). It runs as an
//! ordinary copy job, so progress, Queue, conflict questions and Undo are
//! those of Copy.

use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{CopyOptions, Entry, Location};
use libadwaita as adw;

use super::{JobName, Operations, ShowTarget, Transfer, dialog, valid_new_name, verified_title};
use crate::dialogs::name_field::NameContext;
use crate::i18n::{Fill, gettext, ngettext};

/// The mask the field of several items starts with.
const DEFAULT_MASK: &str = "*_copy.*";

/// What the field's text asks for: where the copy of the first item lands and
/// the options of the job.
struct Plan {
    /// The new name (one item) or the mask (several).
    text: String,
    /// The exact destination of the single item.
    destination: Option<Location>,
    /// Where the cursor goes once the job has finished.
    select: Option<Location>,
}

/// Checks the text of the name field against `entries`: a valid single name
/// that differs from the old one (one item), or a mask that changes every name
/// (several).
fn plan(entries: &[Arc<Entry>], text: &str) -> Result<Plan, String> {
    let names: Vec<String> = entries
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    if entries.len() == 1 {
        if !valid_new_name(text) {
            return Err(gettext("The name must not be empty or contain slashes"));
        }
        if names[0] == text {
            return Err(gettext("The copy needs a name different from the original"));
        }
        let destination = lcmd_core::rename_sibling(&entries[0].location, text)
            .map_err(|_| gettext("This name cannot be used here"))?;
        return Ok(Plan {
            text: text.to_owned(),
            select: Some(destination.clone()),
            destination: Some(destination),
        });
    }
    if !valid_new_name(text) {
        return Err(gettext("The mask must not be empty or contain slashes"));
    }
    let borrowed: Vec<&str> = names.iter().map(String::as_str).collect();
    if let Some(name) = lcmd_core::ops::name_mask::first_unchanged(&borrowed, text) {
        // Translators: {name} is the name of an item that the mask of "Copy here" would leave as it is.
        return Err(
            gettext("The mask would give {name} the name it already has")
                .fill(&[("name", &lcmd_core::shown_name(name))]),
        );
    }
    let first = lcmd_core::ops::name_mask::apply_name_mask(&names[0], text);
    Ok(Plan {
        text: text.to_owned(),
        destination: None,
        select: lcmd_core::rename_sibling(&entries[0].location, &first).ok(),
    })
}

impl Operations {
    /// Shift+F5: copy the marked items into their own folder under a new name.
    #[allow(clippy::too_many_lines)]
    pub fn copy_here(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let side = window.active();
        let entries = window.operation_entries(side);
        let folder = window.location(side);
        if entries.is_empty() || self.refuse(&window, "copy-here", std::slice::from_ref(&folder)) {
            return;
        }
        let single = entries.len() == 1;
        let title = if single {
            // Translators: title of the dialog of "Copy here" for one item (copy it into the same folder under a new name).
            gettext("Copy here")
        } else {
            ngettext(
                "Copy {n} item here",
                "Copy {n} items here",
                entries.len() as u64,
            )
        };
        let (dialog, content) = dialog(&window, &title);
        let field = gtk::Entry::new();
        field.set_widget_name("copy-here-name");
        field.set_activates_default(true);
        content.append(&crate::dialogs::dialog_defaults::caption(
            &if single {
                gettext("Name of the copy")
            } else {
                gettext("Name mask of the copies")
            },
            &field,
        ));
        let original = entries[0].name.to_string_lossy().into_owned();
        field.set_text(if single { &original } else { DEFAULT_MASK });
        content.append(&field);
        if !single {
            let hint = gtk::Label::new(Some(&gettext(
                "In the mask, * is the name and ? one character, e.g. *_copy.*",
            )));
            hint.set_widget_name("copy-here-hint");
            hint.set_wrap(true);
            hint.set_xalign(0.0);
            hint.add_css_class("dim-label");
            content.append(&hint);
        }
        let error = gtk::Label::new(None);
        error.set_widget_name("copy-here-error");
        error.set_wrap(true);
        error.set_xalign(0.0);
        error.add_css_class("error");
        error.set_visible(false);
        content.append(&error);
        let buttons = crate::dialogs::dialog_defaults::button_row();
        let cancel = gtk::Button::with_label(&gettext("Cancel"));
        let queue = gtk::Button::with_label(&gettext("Queue (F2)"));
        // Translators: the button that starts the copy.
        let submit = gtk::Button::with_label(&gettext("Copy"));
        submit.add_css_class("suggested-action");
        buttons.append(&cancel);
        buttons.append(&queue);
        buttons.append(&submit);
        content.append(&buttons);
        let close = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = close.upgrade() {
                dialog.close();
            }
        });
        // The first state (the unchanged name) is no mistake to point at yet:
        // the buttons wait, the message comes with the first edit.
        // The rules of the folder's file system; a taken name is the job's
        // "already exists" question, as for any copy.
        let folder_names = NameContext::of(&window, side, Some(&folder));
        let refresh = {
            let error = error.clone();
            let entries = entries.clone();
            let buttons = [submit.downgrade(), queue.downgrade()];
            // Given the field, and weak buttons, whose handlers hold it: its own
            // handler must not keep it.
            move |field: &gtk::Entry, edited: bool| {
                let text = field.text();
                let problem = plan(&entries, &text).err().or_else(|| {
                    folder_names
                        .info()
                        .filter(|_| single)
                        .and_then(|info| lcmd_core::name_problem(&text, Some(info), false))
                });
                let shown = problem.as_deref().filter(|_| edited);
                error.set_label(shown.unwrap_or_default());
                error.set_visible(shown.is_some());
                if shown.is_some() {
                    field.add_css_class("error");
                } else {
                    field.remove_css_class("error");
                }
                for button in buttons.iter().filter_map(glib::WeakRef::upgrade) {
                    button.set_sensitive(problem.is_none());
                }
            }
        };
        refresh(&field, false);
        field.connect_changed(move |field| refresh(field, true));
        let default_button = submit.clone();
        for (button, background) in [(submit, false), (queue.clone(), true)] {
            let this = self.clone();
            let entries = entries.clone();
            let field = field.clone();
            let folder = folder.clone();
            let dialog = dialog.downgrade();
            button.connect_clicked(move |button| {
                // Kept off by the check of the field.
                if !button.is_sensitive() {
                    return;
                }
                let Ok(plan) = plan(&entries, &field.text()) else {
                    return;
                };
                let verify = this.verify_after_copy();
                let mut options = CopyOptions {
                    preserve_permissions: true,
                    preserve_times: true,
                    verify,
                    follow_symlinks: this.follow_symlinks(),
                    conflict_policy: this.default_policy(),
                    native_copy: this.native_copy(),
                    buffer_size: this.buffer_size(),
                    ..CopyOptions::default()
                };
                let sources: Vec<Location> =
                    entries.iter().map(|entry| entry.location.clone()).collect();
                // One item goes to its exact new location; several into the
                // folder, their names made by the mask.
                let target = if let Some(destination) = &plan.destination {
                    options.exact_destination = true;
                    destination.clone()
                } else {
                    options.rename_mask = Some(plan.text.clone());
                    folder.clone()
                };
                #[cfg(test)]
                {
                    this.last_verify.set(Some(options.verify));
                    this.last_follow_symlinks.set(Some(options.follow_symlinks));
                    this.last_buffer_size.set(options.buffer_size);
                }
                let result = if verify {
                    verified_title(false)
                } else {
                    // Translators: the result of a finished copy job, followed by a count, e.g. "Copied items · 3 items".
                    gettext("Copied items")
                };
                this.show_after(Some(ShowTarget {
                    directory: folder.clone(),
                    select: plan.select.clone(),
                }));
                this.submit(
                    Transfer {
                        operation: lcmd_core::Copy::with_options(sources, target, options),
                        directory_target: None,
                    },
                    JobName::new(gettext("Copy"), result),
                    side,
                    entries.iter().map(|entry| entry.key()).collect(),
                    plan.select,
                    background,
                );
                if let Some(dialog) = dialog.upgrade() {
                    dialog.close();
                }
            });
        }
        let shortcuts = gtk::ShortcutController::new();
        shortcuts.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("F2"),
            Some(gtk::CallbackAction::new(move |_, _| {
                queue.emit_clicked();
                glib::Propagation::Stop
            })),
        ));
        dialog.add_controller(shortcuts);
        crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &default_button);
        // The dialog moves the focus into the field when it is shown, and the
        // field selects everything then: select the name without its extension
        // (the whole mask) right after that.
        let (start, end) = if single {
            crate::panel::column_view::name_selection_range(&original, entries[0].is_dir_like())
        } else {
            (0, -1)
        };
        let applied = std::cell::Cell::new(false);
        let focus = gtk::EventControllerFocus::new();
        let selected = field.downgrade();
        focus.connect_enter(move |_| {
            if !applied.replace(true) {
                let field = selected.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(50), move || {
                    if let Some(field) = field.upgrade() {
                        field.select_region(start, end);
                    }
                });
            }
        });
        field.add_controller(focus);
        dialog.set_focus(Some(&field));
        self.form.set(Some(&dialog));
        dialog.present(Some(&window));
    }
}
