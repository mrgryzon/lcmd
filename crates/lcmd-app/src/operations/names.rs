use std::rc::Rc;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{EntryKey, Location, Side};
use libadwaita as adw;

use super::split_dialog::buttons;
use super::{
    JobId, JobName, Operations, ShowTarget, archive_folder_chain, dialog, resolve_path,
    valid_new_name,
};
use crate::dialogs::name_field::{self, NameContext};
use crate::i18n::{Fill, gettext};

/// A form that asks for one name: the captioned entry, Cancel and `action`.
/// The widgets are named `{id}-name` and `{id}-submit`.
fn name_form(
    window: &crate::window::LcmdWindow,
    title: &str,
    caption: &str,
    action: &str,
    id: &str,
) -> NameForm {
    let (dialog, content) = dialog(window, title);
    let entry = gtk::Entry::new();
    entry.set_widget_name(&format!("{id}-name"));
    content.append(&crate::dialogs::dialog_defaults::caption(caption, &entry));
    content.append(&entry);
    let error = name_field::error_label(&format!("{id}-error"));
    content.append(&error);
    let button = buttons(&content, &dialog, action, &format!("{id}-submit"));
    NameForm {
        dialog,
        entry,
        button,
        error,
    }
}

struct NameForm {
    dialog: adw::Dialog,
    entry: gtk::Entry,
    button: gtk::Button,
    error: gtk::Label,
}

/// Why the path typed for new folders is refused: each new name of it is
/// checked, and a single one against the folder's listing too. `chain`: the
/// path is split at `\` as well and may not climb (archives, servers).
fn folder_path_problem(context: &NameContext, text: &str, chain: bool) -> Option<String> {
    if text.trim().is_empty() {
        return lcmd_core::name_problem("", None, false);
    }
    let separators: &[char] = if chain || cfg!(windows) {
        &['/', '\\']
    } else {
        &['/']
    };
    let absolute = text.starts_with(separators) || std::path::Path::new(text).is_absolute();
    if chain && absolute {
        return lcmd_core::name_problem("/", None, false);
    }
    let parts: Vec<&str> = text
        .split(separators)
        .filter(|part| !part.is_empty())
        .collect();
    let Some(last) = parts.last() else {
        return lcmd_core::name_problem("/", None, false);
    };
    // The rules of the shown folder say nothing about a place typed from the root.
    let info = context.info().filter(|_| !absolute);
    if matches!(*last, "." | "..") {
        return lcmd_core::name_problem(last, None, false);
    }
    for (index, part) in parts.iter().enumerate() {
        if matches!(*part, "." | "..") {
            if chain {
                return lcmd_core::name_problem(part, None, false);
            }
            continue;
        }
        // A drive such as `C:` is not a new folder.
        if absolute && index == 0 && part.ends_with(':') {
            continue;
        }
        if let Some(info) = info
            && let Err(denial) = lcmd_core::check_name(part, info)
        {
            return Some(lcmd_core::shorten_in(&denial.reason, part));
        }
    }
    (!absolute && parts.len() == 1 && context.taken(last, None)).then(|| {
        // Translators: {name} is a file name.
        gettext("“{name}” already exists in this folder").fill(&[("name", last)])
    })
}

fn new_folder_form(window: &crate::window::LcmdWindow) -> NameForm {
    name_form(
        window,
        &gettext("New folder"),
        &gettext("Folder name"),
        &gettext("Create"),
        "mkdir",
    )
}

/// Checks the "New folder" field as it is typed.
fn watch_folder_path(
    window: &crate::window::LcmdWindow,
    side: Side,
    directory: &Location,
    entry: &gtk::Entry,
    error: &gtk::Label,
    button: &gtk::Button,
    chain: bool,
) {
    let context = NameContext::of(window, side, Some(directory));
    let button = button.downgrade();
    name_field::watch(
        entry,
        error,
        move |text| folder_path_problem(&context, text, chain),
        move |valid| {
            if let Some(button) = button.upgrade() {
                button.set_sensitive(valid);
            }
        },
    );
}

impl Operations {
    /// F7 inside an archive changed in place: asks for a name (one folder, or
    /// a path of new folders below the current one) and creates it there.
    pub(super) fn mkdir_in_archive(self: &Rc<Self>, side: Side, directory: Location) {
        self.mkdir_in_chain(side, directory);
    }

    /// The "New folder" dialog for a folder whose names are not native
    /// paths (inside an archive, or a remote folder): one folder, or a path of
    /// new folders below the current one.
    pub(super) fn mkdir_in_chain(self: &Rc<Self>, side: Side, directory: Location) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let NameForm {
            dialog,
            entry,
            button,
            error,
        } = new_folder_form(&window);
        watch_folder_path(&window, side, &directory, &entry, &error, &button, true);
        let this = self.clone();
        let close = dialog.downgrade();
        let field = entry.clone();
        button.connect_clicked(move |_| {
            let text = field.text();
            let chain = if matches!(directory, Location::Remote { .. }) {
                lcmd_core::ops::remote_folder_chain(&directory, text.trim())
            } else {
                archive_folder_chain(&directory, text.trim())
            };
            let Some(locations) = chain else {
                field.add_css_class("error");
                return;
            };
            let selection = locations.first().cloned();
            this.ask_folder_again_on_failure(side, &directory, &text);
            this.show_after(Some(ShowTarget {
                directory: directory.clone(),
                select: selection.clone(),
            }));
            let id = this.submit_with(
                lcmd_core::Mkdir::many(locations).below(directory.clone()),
                JobName::new(gettext("New folder"), gettext("Created folder")),
                side,
                Vec::new(),
                selection,
                true,
                false,
            );
            // A server that does not answer: the window says so and cancels.
            if matches!(directory, Location::Remote { .. }) {
                // Creating a folder can be given up with no half-done work.
                this.cancel_with_escape(id);
                this.show_progress_later(id);
            }
            if let Some(dialog) = close.upgrade() {
                dialog.close();
            }
        });
        crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &button);
        self.form.set(Some(&dialog));
        dialog.present(Some(&window));
    }

    /// Opens the "New folder" dialog again, with what was typed and the
    /// reason, when the system refuses the folder the next job creates.
    fn ask_folder_again_on_failure(self: &Rc<Self>, side: Side, directory: &Location, text: &str) {
        let weak = Rc::downgrade(self);
        let directory = directory.clone();
        let text = text.to_owned();
        self.after_next_failure(Box::new(move |reason| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let Some(window) = this.window.upgrade() else {
                return;
            };
            // Only where the user still is, with nothing else open.
            if window.visible_dialog().is_some()
                || window.active() != side
                || window.location(side) != directory
            {
                return;
            }
            this.mkdir();
            let Some(dialog) = window.visible_dialog() else {
                return;
            };
            let mut pending: Vec<gtk::Widget> = dialog.child().into_iter().collect();
            let (mut entry, mut error) = (None, None);
            while let Some(widget) = pending.pop() {
                match widget.widget_name().as_str() {
                    "mkdir-name" => entry = widget.downcast_ref::<gtk::Entry>().cloned(),
                    "mkdir-error" => error = widget.downcast_ref::<gtk::Label>().cloned(),
                    _ => {
                        let mut child = widget.first_child();
                        while let Some(next) = child {
                            child = next.next_sibling();
                            pending.push(next);
                        }
                    }
                }
            }
            if let Some((entry, error)) = entry.zip(error) {
                entry.set_text(&text);
                name_field::show(&entry, &error, Some(reason));
            }
        }));
    }

    pub fn mkdir(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let side = window.active();
        if self.refuse(&window, "mkdir", &[window.location(side)]) {
            return;
        }
        // Structural: the name is resolved against a native path, a remote URI,
        // or inside an archive changed in place.
        let directory = window.location(side);
        if matches!(directory, Location::Archive { .. }) {
            if self.changed_inside(side) {
                self.mkdir_in_archive(side, directory);
            }
            return;
        }
        if matches!(directory, Location::Remote { .. }) {
            self.mkdir_in_chain(side, directory);
            return;
        }
        let Location::Local(base) = directory else {
            return;
        };
        let NameForm {
            dialog,
            entry,
            button,
            error,
        } = new_folder_form(&window);
        let shown = Location::local(&base);
        watch_folder_path(&window, side, &shown, &entry, &error, &button, false);
        let this = self.clone();
        let close = dialog.downgrade();
        let field = entry.clone();
        button.connect_clicked(move |_| {
            let text = field.text();
            if text.trim().is_empty() {
                field.add_css_class("error");
                return;
            }
            let path = resolve_path(&base, &text);
            let selection = path
                .strip_prefix(&base)
                .ok()
                .and_then(|relative| relative.components().next())
                .map(|first| Location::local(base.join(first.as_os_str())));
            let location = Location::local(path);
            this.ask_folder_again_on_failure(side, &Location::local(&base), &text);
            this.show_after(Some(ShowTarget {
                directory: Location::local(&base),
                select: selection.clone(),
            }));
            this.submit(
                lcmd_core::Mkdir::new(location.clone()).below(Location::local(&base)),
                JobName::new(gettext("New folder"), gettext("Created folder")),
                side,
                Vec::new(),
                selection,
                true,
            );
            if let Some(dialog) = close.upgrade() {
                dialog.close();
            }
        });
        crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &button);
        self.form.set(Some(&dialog));
        dialog.present(Some(&window));
    }

    /// F2 or Shift+F6: edit the name of the cursor item in its row (Full and
    /// Brief view). Up and Down then move the editor to the previous or next
    /// item. Views that cannot edit in place (Thumbnails, Branch view) use the
    /// dialog.
    pub fn rename(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if self.refuse(&window, "rename", &[window.location(window.active())]) {
            return;
        }
        if window.panel(window.active()).begin_inline_rename() {
            return;
        }
        self.rename_dialog();
    }

    pub(super) fn rename_dialog(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let side = window.active();
        let Some(entry) = window.panel(side).selected_entry() else {
            return;
        };
        let NameForm {
            dialog,
            entry: field,
            button,
            error,
        } = name_form(
            &window,
            &gettext("Rename"),
            &gettext("New name"),
            &gettext("Rename"),
            "rename",
        );
        let old = entry.name.to_string_lossy().into_owned();
        field.set_text(&old);
        let context = NameContext::of(
            &window,
            side,
            lcmd_core::parent_location(&entry.location).as_ref(),
        );
        let confirm = button.downgrade();
        name_field::watch(
            &field,
            &error,
            move |name| context.problem(name, Some(&old)),
            move |valid| {
                if let Some(confirm) = confirm.upgrade() {
                    confirm.set_sensitive(valid);
                }
            },
        );
        let this = self.clone();
        let close = dialog.downgrade();
        let input = field.clone();
        button.connect_clicked(move |_| {
            let name = input.text();
            let Some(destination) = valid_new_name(&name)
                .then(|| lcmd_core::rename_sibling(&entry.location, name.as_str()).ok())
                .flatten()
            else {
                input.add_css_class("error");
                return;
            };
            let mut op = lcmd_core::Move::new(vec![entry.location.clone()], destination.clone());
            op.options.copy_options.exact_destination = true;
            if let Location::Local(path) = &destination {
                this.show_after(ShowTarget::item(path));
            }
            let id = this.submit_with(
                op,
                JobName::new(gettext("Rename"), gettext("Renamed")),
                side,
                vec![entry.key()],
                Some(destination),
                false,
                false,
            );
            this.mark_rename(id);
            if let Some(dialog) = close.upgrade() {
                dialog.close();
            }
        });
        crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &button);
        self.form.set(Some(&dialog));
        dialog.present(Some(&window));
    }

    pub fn multi_rename(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if window.refuse_denied_action("multi-rename") {
            return;
        }
        let side = window.active();
        // Items outside local folders are listed too: the plan marks them with
        // the reason they cannot be renamed.
        let entries = window
            .operation_entries(side)
            .into_iter()
            .map(|entry| (*entry).clone())
            .collect::<Vec<_>>();
        if entries.is_empty() {
            // The ".." row is the one row without an entry.
            let panel = window.panel(side);
            let on_parent = panel.selected_entry().is_none() && !panel.entries().is_empty();
            let text = if on_parent {
                // Translators: Multi-rename was asked for with nothing marked
                // and the cursor on the ".." row.
                gettext("Mark files to rename: “..” is the parent folder")
            } else {
                gettext("There is nothing to rename here")
            };
            window.notify(crate::window::notice::Notice::new(text));
            return;
        }
        let this = self.clone();
        let apply: crate::tools::multi_rename::ApplyRename =
            Rc::new(move |plan, done| this.start_multi_rename(plan.clone(), done));
        let this = self.clone();
        let undo: crate::tools::multi_rename::UndoRename =
            Rc::new(move |done| this.start_rename_undo(false, Some(done)));
        let this = self.clone();
        let can_undo: crate::tools::multi_rename::CanUndo =
            Rc::new(move || this.rename_log.borrow().can_undo());
        crate::tools::multi_rename::open(
            &window,
            entries,
            crate::tools::multi_rename::Callbacks {
                apply,
                undo,
                can_undo,
            },
        );
    }

    /// Rename `entry` to `name` from the inline editor, through the same
    /// move operation as the dialog (local and remote locations, conflicts
    /// are asked about by the job). `follow` moves the cursor to the renamed
    /// item once the listing has refreshed. Errors show as a toast.
    pub fn rename_entry(
        self: &Rc<Self>,
        side: Side,
        entry: &lcmd_core::Entry,
        name: &str,
        follow: bool,
    ) {
        self.rename_with(side, entry, name, follow, lcmd_core::ConflictPolicy::Ask);
    }

    /// A rename from an editor that goes on to act on the item: `done` runs
    /// only once the item has the new name. A name that is taken is not asked
    /// about, as an answer could give the item yet another name.
    pub(crate) fn rename_for_editor(
        self: &Rc<Self>,
        side: Side,
        entry: &lcmd_core::Entry,
        name: &str,
        done: super::OnSuccess,
    ) {
        self.after_next_success(Some(done));
        self.rename_with(side, entry, name, false, lcmd_core::ConflictPolicy::Skip);
        // Nothing was submitted for a name that is not valid.
        self.after_next_success(None);
    }

    fn rename_with(
        self: &Rc<Self>,
        side: Side,
        entry: &lcmd_core::Entry,
        name: &str,
        follow: bool,
        conflict_policy: lcmd_core::ConflictPolicy,
    ) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let context = NameContext::of(
            &window,
            side,
            lcmd_core::parent_location(&entry.location).as_ref(),
        );
        let old = entry.name.to_string_lossy();
        let destination = match context.problem(name, Some(&old)) {
            // An editor that goes on to act on the item skips a taken name.
            Some(problem)
                if conflict_policy == lcmd_core::ConflictPolicy::Ask
                    || !context.taken(name, Some(&old)) =>
            {
                Err(problem)
            }
            _ => {
                lcmd_core::rename_sibling(&entry.location, name).map_err(|error| error.to_string())
            }
        };
        let destination = match destination {
            Ok(destination) => destination,
            Err(error) => {
                // Translators: {error} is the error message.
                window.notify(crate::window::notice::Notice::new(
                    gettext("Rename failed: {error}").fill(&[("error", &error)]),
                ));
                return;
            }
        };
        let mut op = lcmd_core::Move::new(vec![entry.location.clone()], destination.clone());
        op.options.copy_options.exact_destination = true;
        op.options.copy_options.conflict_policy = conflict_policy;
        // Background: no progress window, which would take the keyboard focus
        // from an editor that has already moved on to the next item.
        let id = self.submit_with(
            op,
            JobName::new(gettext("Rename"), gettext("Renamed")),
            side,
            vec![entry.key()],
            follow.then_some(destination),
            true,
            false,
        );
        self.mark_rename(id);
    }

    /// Says that the job `id` renames one item (see `Job::renames`).
    fn mark_rename(&self, id: JobId) {
        if let Some(job) = self.jobs.borrow_mut().get_mut(&id) {
            job.renames = true;
        }
    }

    /// Submits the properties editor's change as one job. It runs in the
    /// background (the job list shows it); the panels refresh when it ends
    /// and per-item failures come back as a partial outcome in the toast.
    pub(crate) fn change_attributes(
        self: &Rc<Self>,
        operation: lcmd_core::perms::ChangeAttributes,
        side: Side,
        keys: Vec<EntryKey>,
    ) {
        self.submit_with(
            operation,
            JobName::new(gettext("Change attributes"), gettext("Changed attributes")),
            side,
            keys,
            None,
            true,
            true,
        );
    }
}
