//! "Create link…" (Ctrl+Shift+F5) and "New file…" (Shift+F4): their dialogs.
//!
//! The decisions live in `lcmd_core`: [`lcmd_core::plan_links`] turns the typed
//! text into links, [`lcmd_core::Link`] creates them as a job, and
//! [`lcmd_core::Vfs::create_file`] creates the empty file atomically. This module
//! only asks the questions and shows the result.

use super::JobName;
use crate::dialogs::name_field::{self, NameContext};
use std::cell::Cell;
use std::path::PathBuf;

use lcmd_core::{LinkKind, TargetStyle};

#[allow(clippy::wildcard_imports)]
use super::*;

/// A field of a dialog with its caption above it.
pub(super) fn field<W: IsA<gtk::Widget>>(content: &gtk::Box, caption: &str, widget: &W) {
    content.append(&crate::dialogs::dialog_defaults::caption(caption, widget));
    content.append(widget);
}

fn error_label(name: &str) -> gtk::Label {
    let error = gtk::Label::new(None);
    error.set_widget_name(name);
    error.set_xalign(0.0);
    error.set_wrap(true);
    error.add_css_class("error");
    error.set_visible(false);
    error
}

fn show_error(label: &gtk::Label, message: &str) {
    label.set_label(message);
    label.set_visible(true);
}

pub(super) fn buttons(content: &gtk::Box, dialog: &adw::Dialog, action: &str) -> gtk::Button {
    let row = crate::dialogs::dialog_defaults::button_row();
    row.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    let submit = gtk::Button::with_label(action);
    submit.add_css_class("suggested-action");
    row.append(&cancel);
    row.append(&submit);
    content.append(&row);
    let close = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = close.upgrade() {
            dialog.close();
        }
    });
    submit
}

/// What the link dialog was opened for.
struct LinkContext {
    side: Side,
    sources: Vec<PathBuf>,
    keys: Vec<EntryKey>,
    /// The folder of the active panel: base of relative text.
    base: PathBuf,
}

impl Operations {
    /// Ctrl+Shift+F5: links to the marked items (else the cursor item), created
    /// in the other panel's folder.
    #[allow(clippy::too_many_lines)]
    pub fn link(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let side = window.active();
        let entries = window.operation_entries(side);
        if entries.is_empty() || self.refuse(&window, "link", &[]) {
            return;
        }
        let sources: Vec<PathBuf> = entries
            .iter()
            .filter_map(|entry| match &entry.location {
                Location::Local(path) => Some(path.clone()),
                _ => None,
            })
            .collect();
        if sources.len() != entries.len() {
            window.notify(crate::window::notice::Notice::new(gettext(
                "Links can only point to items in local folders",
            )));
            return;
        }
        // The links go to the other panel's folder, else to the active panel's.
        let (destination, base) = match (window.location(side.other()), window.location(side)) {
            (Location::Local(other), Location::Local(own)) => (other, own),
            (Location::Local(other), _) => (other.clone(), other),
            (_, Location::Local(own)) => (own.clone(), own),
            _ => {
                window.notify(crate::window::notice::Notice::new(gettext(
                    "Links can only be created in local folders",
                )));
                return;
            }
        };
        let request = Rc::new(LinkContext {
            side,
            sources,
            keys: entries.iter().map(|entry| entry.key()).collect(),
            base,
        });
        let single = request.sources.len() == 1;
        let title = if single {
            gettext("Create link")
        } else {
            ngettext(
                "Create 1 link",
                "Create {n} links",
                request.sources.len() as u64,
            )
        };
        let (dialog, content) = dialog(&window, &title);
        content.set_widget_name("link-dialog");

        let link = gtk::Entry::new();
        link.set_widget_name("link-name");
        let target = gtk::Entry::new();
        target.set_widget_name("link-target");
        if single {
            let name = entries[0].name.clone();
            link.set_text(&destination.join(name).to_string_lossy());
            link.set_tooltip_text(Some(&gettext(
                "Path of the new link; a folder here receives a link named like the target",
            )));
            field(&content, &gettext("Link name"), &link);
            target.set_text(&request.sources[0].to_string_lossy());
            target.set_tooltip_text(Some(&gettext("The item the link points to")));
            field(&content, &gettext("Points to"), &target);
        } else {
            link.set_text(&destination.to_string_lossy());
            link.set_tooltip_text(Some(&gettext(
                "The folder that receives one link per selected item",
            )));
            field(&content, &gettext("Create links in folder"), &link);
            let count = gtk::Label::new(Some(&ngettext(
                "1 selected item",
                "{n} selected items",
                request.sources.len() as u64,
            )));
            count.set_xalign(0.0);
            count.add_css_class("dim-label");
            content.append(&count);
        }

        let kind = gtk::DropDown::from_strings(&[&gettext("Symbolic link"), &gettext("Hard link")]);
        kind.set_widget_name("link-kind");
        kind.set_tooltip_text(Some(&gettext(
            "A symbolic link names its target; a hard link is a second name of the same file on the same file system",
        )));
        crate::a11y::label(&kind, &gettext("Type"));
        field(&content, &gettext("Type"), &kind);
        let style =
            gtk::DropDown::from_strings(&[&gettext("Absolute path"), &gettext("Relative path")]);
        style.set_widget_name("link-style");
        style.set_tooltip_text(Some(&gettext(
            "How a symbolic link names its target: relative links keep working when both are moved together",
        )));
        crate::a11y::label(&style, &gettext("Target path"));
        field(&content, &gettext("Target path"), &style);
        let hard_note = gtk::Label::new(Some(&gettext(
            "A hard link cannot point to a folder or to another file system.",
        )));
        hard_note.set_xalign(0.0);
        hard_note.set_wrap(true);
        hard_note.add_css_class("dim-label");
        hard_note.set_visible(false);
        content.append(&hard_note);
        {
            let style = style.clone();
            let hard_note = hard_note.clone();
            kind.connect_selected_notify(move |kind| {
                let hard = kind.selected() == 1;
                style.set_sensitive(!hard);
                hard_note.set_visible(hard);
            });
        }
        let error = error_label("link-error");
        content.append(&error);
        let create = buttons(&content, &dialog, &gettext("Create"));
        create.set_widget_name("link-create");

        let this = self.clone();
        let close = dialog.downgrade();
        create.connect_clicked(move |_| {
            let items = match lcmd_core::ops::plan_links(
                &request.sources,
                &link.text(),
                &target.text(),
                &request.base,
            ) {
                Ok(items) => items,
                Err(problem) => {
                    show_error(&error, &problem.to_string());
                    return;
                }
            };
            let hard = kind.selected() == 1;
            let mut operation = lcmd_core::Link::new(
                items.clone(),
                if hard {
                    LinkKind::Hard
                } else {
                    LinkKind::Symbolic
                },
            );
            operation.style = if style.selected() == 1 {
                TargetStyle::Relative
            } else {
                TargetStyle::Absolute
            };
            operation.conflict_policy = this.default_policy();
            let shown = match items.as_slice() {
                [only] => ShowTarget::item(&only.link),
                _ => items
                    .first()
                    .and_then(|first| first.link.parent())
                    .map(|directory| ShowTarget {
                        directory: Location::local(directory),
                        select: None,
                    }),
            };
            this.show_after(shown);
            this.submit(
                operation,
                JobName::new(gettext("Create link"), gettext("Created links")),
                request.side,
                request.keys.clone(),
                None,
                true,
            );
            if let Some(dialog) = close.upgrade() {
                dialog.close();
            }
        });
        crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &create);
        self.form.set(Some(&dialog));
        dialog.present(Some(&window));
    }

    /// Shift+F4: asks for a name, creates the empty file in the active panel's
    /// folder, puts the cursor on it and opens it in the editor (as F4 does).
    pub fn new_file(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let side = window.active();
        let directory = window.location(side);
        if self.refuse(&window, "new-file", std::slice::from_ref(&directory)) {
            return;
        }
        if !matches!(directory, Location::Local(_) | Location::Remote { .. })
            && !self.changed_inside(side)
        {
            return;
        }
        let (dialog, content) = dialog(&window, &gettext("New file"));
        content.set_widget_name("new-file-dialog");
        let name = gtk::Entry::new();
        name.set_widget_name("new-file-name");
        let default = gettext("new file.txt");
        name.set_text(&default);
        name.set_placeholder_text(Some(&gettext("File name")));
        name.set_tooltip_text(Some(&gettext("Name of the empty file to create")));
        field(&content, &gettext("File name"), &name);
        let error = name_field::error_label("new-file-error");
        content.append(&error);
        let create = buttons(&content, &dialog, &gettext("Create"));
        create.set_widget_name("new-file-create");
        // A name that is taken is not refused: the existing file is offered.
        {
            let folder_names = NameContext::of(&window, side, Some(&directory));
            // Its handler holds the field.
            let confirm = create.downgrade();
            name_field::watch(
                &name,
                &error,
                move |text| lcmd_core::name_problem(text.trim(), folder_names.info(), false),
                move |valid| {
                    if let Some(confirm) = confirm.upgrade() {
                        confirm.set_sensitive(valid);
                    }
                },
            );
        }

        let this = self.clone();
        let close = dialog.downgrade();
        let field_name = name.clone();
        create.connect_clicked(move |_| {
            let text = field_name.text();
            let text = text.trim();
            if !valid_new_name(text) {
                return;
            }
            let Some(window) = this.window.upgrade() else {
                return;
            };
            let Some(location) = child_location(&directory, text) else {
                return;
            };
            Self::create_file(&window, side, location, text.to_owned(), close.clone());
        });
        crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &create);
        // Typing replaces the name and keeps the extension. The dialog moves the
        // focus into the entry when it is shown, and the entry selects everything
        // then: select the stem right after that.
        let stem = i32::try_from(lcmd_core::ops::new_file::stem_chars(&default)).unwrap_or(0);
        let applied = Cell::new(false);
        let focus = gtk::EventControllerFocus::new();
        let field_name = name.downgrade();
        focus.connect_enter(move |_| {
            if !applied.replace(true) {
                let entry = field_name.clone();
                glib::timeout_add_local_once(Duration::from_millis(50), move || {
                    if let Some(entry) = entry.upgrade() {
                        entry.select_region(0, stem);
                    }
                });
            }
        });
        name.add_controller(focus);
        self.form.set(Some(&dialog));
        dialog.present(Some(&window));
    }

    /// Creates the empty file on a worker thread, then selects it and opens it in
    /// the editor. An existing name is never opened for writing: the user may
    /// open the existing file instead.
    fn create_file(
        window: &LcmdWindow,
        side: Side,
        location: Location,
        name: String,
        dialog: glib::WeakRef<adw::Dialog>,
    ) {
        enum Created {
            New(Option<lcmd_core::undo::Step>),
            ExistingFile,
            ExistingFolder,
            Failed(String),
        }
        let registry = window.registry();
        let worker = location.clone();
        let weak = window.downgrade();
        glib::spawn_future_local(async move {
            let created = gio::spawn_blocking(move || {
                let vfs = registry.resolve(&worker);
                match vfs.create_file(&worker) {
                    Ok(()) => Created::New(lcmd_core::undo::created_step(
                        &registry,
                        &lcmd_core::CancelToken::default(),
                        &worker,
                    )),
                    Err(error) if error.is_already_exists() => match vfs.stat(&worker) {
                        Ok(entry) if entry.is_dir_like() => Created::ExistingFolder,
                        _ => Created::ExistingFile,
                    },
                    Err(error) => Created::Failed(error.to_string()),
                }
            })
            .await
            .unwrap_or_else(|_| Created::Failed(gettext("File creation stopped unexpectedly")));
            let Some(window) = weak.upgrade() else {
                return;
            };
            let close = |dialog: &glib::WeakRef<adw::Dialog>| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.close();
                }
            };
            match created {
                Created::New(step) => {
                    close(&dialog);
                    window
                        .operations()
                        .record_step(lcmd_core::undo::Action::NewFile, step);
                    window.dispatch(Msg::Refresh);
                    window
                        .operations()
                        .refresh_unwatched_panels(Some(window.active()));
                    window.select_location_when_loaded(side, location.clone());
                    if let Location::Local(path) = &location {
                        window.interactions().open_in_editor(path);
                    }
                }
                Created::ExistingFolder => {
                    // Translators: {name} is the name the user typed.
                    show_form_error(
                        &dialog,
                        &gettext("A folder named \"{name}\" already exists")
                            .fill(&[("name", &name)]),
                    );
                }
                Created::ExistingFile => {
                    close(&dialog);
                    ask_open_existing(&window, side, location, &name);
                }
                Created::Failed(message) => {
                    show_form_error(
                        &dialog,
                        // Translators: {error} is the error message.
                        &gettext("Could not create the file: {error}").fill(&[("error", &message)]),
                    );
                }
            }
        });
    }
}

/// Shows `message` in the error label of the still open dialog.
fn show_form_error(dialog: &glib::WeakRef<adw::Dialog>, message: &str) {
    let Some(dialog) = dialog.upgrade() else {
        return;
    };
    let Some(content) = dialog.child() else {
        return;
    };
    let mut stack = vec![content];
    while let Some(widget) = stack.pop() {
        if widget.widget_name() == "new-file-error"
            && let Some(label) = widget.downcast_ref::<gtk::Label>()
        {
            show_error(label, message);
            return;
        }
        let mut child = widget.first_child();
        while let Some(next) = child {
            child = next.next_sibling();
            stack.push(next);
        }
    }
}

/// "name already exists": offers to open the existing file instead.
fn ask_open_existing(window: &LcmdWindow, side: Side, location: Location, name: &str) {
    // Translators: {name} is a file name.
    let heading = gettext("\"{name}\" already exists").fill(&[("name", &name)]);
    let alert = crate::dialogs::question_dialog::QuestionDialog::new(
        Some(&heading),
        Some(&gettext(
            "The file was not changed. Do you want to open the existing file instead?",
        )),
    );
    alert.set_widget_name("new-file-exists");
    alert.add_response("cancel", &gettext("Cancel"));
    alert.add_response("open", &gettext("Open existing file"));
    alert.set_response_appearance("open", adw::ResponseAppearance::Suggested);
    alert.set_default_response(Some("open"));
    alert.set_close_response("cancel");
    let weak = window.downgrade();
    alert.connect_response(None, move |_, response| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        if response != "open" {
            return;
        }
        window.select_location_when_loaded(side, location.clone());
        if let Location::Local(path) = &location {
            window.interactions().open_in_editor(path);
        }
    });
    alert.present(Some(window));
}

/// The location of `name` inside `directory` (local and remote folders).
pub(super) fn child_location(directory: &Location, name: &str) -> Option<Location> {
    if crate::plugins::places::is_place(directory) {
        return crate::plugins::places::child(directory, name);
    }
    match directory {
        Location::Local(path) => Some(Location::local(path.join(name))),
        Location::Remote { uri } => Some(Location::Remote {
            uri: lcmd_gio::file_for_uri(uri).child(name).uri().to_string(),
        }),
        Location::Archive { container, inner } => Some(Location::Archive {
            container: container.clone(),
            inner: lcmd_core::location::ArchivePath(inner.0.join(name)),
        }),
        Location::Virtual { .. } => None,
    }
}
