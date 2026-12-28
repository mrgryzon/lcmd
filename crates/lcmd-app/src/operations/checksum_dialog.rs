//! Checksum files: the "Create checksum file" dialog and the results of
//! "Verify checksum file". The hashing, the file formats and the jobs are in
//! `lcmd_core::checksum`; this file only asks the questions and shows the answer.
//!
//! The verification result is a dialog with a virtualised list (one row per
//! listed file: OK, failed, missing, unreadable, invalid line) rather than a
//! results panel: it is the answer to one command, it has to stay readable while
//! the panels are used to fix the problems, and a verification of thousands of
//! files must not replace a panel's folder. "Select failed files" brings the
//! marks into the panel.

use super::JobName;
use crate::dialogs::dialog_defaults::{caption, group_caption};
use lcmd_core::checksum::{
    Algorithm, ChecksumLayout, CreateChecksums, VerifyChecksums, VerifyItem, VerifyReport,
    VerifyStatus, default_file_name, is_checksum_file_name, location_name, safe_components,
};
use lcmd_core::policy::check;
use lcmd_core::{FsOperation, OpContext};

#[allow(clippy::wildcard_imports)]
use super::*;

/// Whether a checksum file can be written into the folder `location` of the panel
/// on `side` (a real folder whose file system is writable as far as known).
pub(super) fn writable(window: &LcmdWindow, side: Side, location: &Location) -> bool {
    matches!(location, Location::Local(_) | Location::Remote { .. })
        && window.panel_fs_info(side).is_none_or(|info| {
            check(FsOperation::CreateFile, &OpContext::new().target(&info)).is_ok()
        })
}

/// The location of `name` in the local folder `directory`, if it is local.
fn local_child(directory: &Location, name: &str) -> Option<Location> {
    match directory {
        Location::Local(path) => Some(Location::local(path.join(name))),
        _ => None,
    }
}

impl Operations {
    /// Asks for the algorithm and the layout, then creates checksum files for the
    /// marked files (or the one under the cursor) as a job.
    #[allow(clippy::too_many_lines)]
    pub fn checksum_create(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if window.refuse_denied_action("checksum-create") {
            return;
        }
        let side = window.active();
        let entries = window.operation_entries(side);
        if entries.is_empty() {
            return;
        }
        let sources: Vec<Location> = entries.iter().map(|entry| entry.location.clone()).collect();
        let here = window.location(side);
        let other = window.location(side.other());
        let here_ok = writable(&window, side, &here);
        let other_ok = writable(&window, side.other(), &other);
        if !here_ok && !other_ok {
            window.notify(
                crate::window::notice::Notice::new(gettext(
                    "Neither panel shows a folder a checksum file can be written to",
                ))
                .high()
                .timeout(4),
            );
            return;
        }
        // Names are relative to the folder the files are in. In a results view
        // (a virtual folder) that is the folder of the first file.
        let base = match &here {
            Location::Virtual { .. } => {
                lcmd_core::parent_location(&sources[0]).unwrap_or_else(|| here.clone())
            }
            _ => here.clone(),
        };
        let title = gettext("Create checksum file");
        let (dialog, content) = dialog(&window, &title);
        // Translators: {size} is a total size such as "1.5 MB".
        let bytes: u64 = entries.iter().filter_map(|entry| entry.size).sum();
        let selected = ngettext(
            "1 selected · {size}",
            "{n} selected · {size}",
            entries.len() as u64,
        )
        .fill(&[("size", &crate::appearance::size_format::format(bytes))]);
        let selected = gtk::Label::new(Some(&selected));
        selected.set_xalign(0.0);
        selected.set_wrap(true);
        content.append(&selected);
        content.set_widget_name("checksum-create-dialog");

        let labels: Vec<&str> = Algorithm::ALL
            .iter()
            .map(|algorithm| algorithm.label())
            .collect();
        let algorithm = gtk::DropDown::from_strings(&labels);
        algorithm.set_widget_name("checksum-algorithm");
        algorithm.set_tooltip_text(Some(&gettext("Hash algorithm")));
        crate::a11y::label(&algorithm, &gettext("Hash algorithm"));
        content.append(&caption(&gettext("Algorithm"), &algorithm));
        content.append(&algorithm);

        let single = gtk::CheckButton::with_label(&gettext("One file for all selected files"));
        let per_file = gtk::CheckButton::with_label(&gettext("One file for each file"));
        per_file.set_group(Some(&single));
        single.set_active(true);
        single.set_widget_name("checksum-single");
        per_file.set_widget_name("checksum-per-file");
        content.append(&single);
        let name = gtk::Entry::new();
        name.set_widget_name("checksum-name");
        name.set_placeholder_text(Some(&gettext("Checksum file name")));
        name.set_tooltip_text(Some(&gettext("Checksum file name")));
        let base_name = location_name(&base);
        let default_name = {
            let sources = sources.clone();
            move |algorithm: Algorithm| -> String {
                let stem = if sources.len() == 1 {
                    location_name(&sources[0])
                } else {
                    base_name.clone()
                };
                default_file_name(&stem, algorithm)
            }
        };
        let automatic = Rc::new(RefCell::new(default_name(Algorithm::Sha256)));
        name.set_text(&automatic.borrow());
        content.append(&name);
        content.append(&per_file);

        let in_here = gtk::CheckButton::with_label(&gettext("Write into this folder"));
        let in_other =
            gtk::CheckButton::with_label(&gettext("Write into the other panel's folder"));
        in_other.set_group(Some(&in_here));
        in_here.set_widget_name("checksum-here");
        in_other.set_widget_name("checksum-other");
        in_here.set_sensitive(here_ok);
        in_other.set_sensitive(other_ok);
        if here_ok {
            in_here.set_active(true);
        } else {
            in_other.set_active(true);
        }
        content.append(&group_caption(&gettext("Location")));
        content.append(&in_here);
        content.append(&in_other);
        let note = gtk::Label::new(None);
        note.set_wrap(true);
        note.set_xalign(0.0);
        note.add_css_class("dim-label");
        content.append(&note);
        let error = gtk::Label::new(None);
        error.set_widget_name("checksum-error");
        error.set_wrap(true);
        error.set_xalign(0.0);
        error.add_css_class("error");
        error.set_visible(false);
        content.append(&error);

        let update_note = {
            let note = note.clone();
            let in_other = in_other.clone();
            move || {
                note.set_label(&if in_other.is_active() {
                    gettext(
                        "The names are relative to the files' folder. Move the checksum file there to verify it. An existing file with the same name is replaced.",
                    )
                } else {
                    gettext("An existing file with the same name is replaced.")
                });
            }
        };
        let update_note = crate::dialogs::dialog_defaults::while_open(&dialog, update_note);
        update_note();
        {
            let update_note = update_note.clone();
            in_other.connect_toggled(move |_| update_note());
        }
        {
            // A new name clears the complaint about the previous one.
            let error = error.clone();
            name.connect_changed(move |entry| {
                entry.remove_css_class("error");
                error.set_visible(false);
            });
        }
        {
            let name = name.clone();
            per_file.connect_toggled(move |button| name.set_sensitive(!button.is_active()));
        }
        {
            let name = name.clone();
            let automatic = automatic.clone();
            algorithm.connect_selected_notify(move |dropdown| {
                let Some(chosen) = Algorithm::ALL.get(dropdown.selected() as usize).copied() else {
                    return;
                };
                // Follow the algorithm only while the name is the suggested one.
                if name.text() == *automatic.borrow() {
                    let next = default_name(chosen);
                    name.set_text(&next);
                    *automatic.borrow_mut() = next;
                }
            });
        }

        let buttons = crate::dialogs::dialog_defaults::button_row();
        let cancel = gtk::Button::with_label(&gettext("Cancel"));
        let submit = gtk::Button::with_label(&gettext("Create"));
        submit.add_css_class("suggested-action");
        submit.set_widget_name("checksum-submit");
        buttons.append(&cancel);
        buttons.append(&submit);
        content.append(&buttons);
        let close = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = close.upgrade() {
                dialog.close();
            }
        });

        let this = self.clone();
        let close = dialog.downgrade();
        let keys: Vec<EntryKey> = entries.iter().map(|entry| entry.key()).collect();
        submit.connect_clicked(move |_| {
            let chosen = Algorithm::ALL
                .get(algorithm.selected() as usize)
                .copied()
                .unwrap_or_default();
            let output = if in_other.is_active() {
                other.clone()
            } else {
                here.clone()
            };
            let (layout, file_title, select) = if single.is_active() {
                let text = name.text();
                let text = text.trim();
                if safe_components(text).is_none_or(|parts| parts.len() != 1) {
                    name.add_css_class("error");
                    error.set_label(&gettext("Enter a file name without folders."));
                    error.set_visible(true);
                    return;
                }
                (
                    ChecksumLayout::Single {
                        name: text.to_owned(),
                    },
                    gettext("Created checksum file"),
                    local_child(&output, text),
                )
            } else {
                (
                    ChecksumLayout::PerFile,
                    gettext("Created checksum files"),
                    None,
                )
            };
            this.show_after(Some(ShowTarget {
                directory: output.clone(),
                select: select.clone(),
            }));
            let operation = CreateChecksums::new(
                sources.clone(),
                base.clone(),
                output.clone(),
                chosen,
                layout,
            );
            this.submit(
                operation,
                JobName::new(gettext("Create checksum file"), file_title),
                side,
                keys.clone(),
                select.filter(|_| output == here),
                false,
            );
            if let Some(dialog) = close.upgrade() {
                dialog.close();
            }
        });
        crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &submit);
        self.form.set(Some(&dialog));
        dialog.present(Some(&window));
    }

    /// Verifies the checksum files among the marked files (or under the cursor)
    /// as a job; the results open in a dialog when it has finished.
    pub fn checksum_verify(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if window.refuse_denied_action("checksum-verify") {
            return;
        }
        let side = window.active();
        let files: Vec<Location> = window
            .operation_entries(side)
            .iter()
            .filter(|entry| {
                !entry.is_dir_like() && is_checksum_file_name(&entry.name.to_string_lossy())
            })
            .map(|entry| entry.location.clone())
            .collect();
        if files.is_empty() {
            window.notify(
                crate::window::notice::Notice::new(gettext(
                    "Select a checksum file first (.sha256, .sha1, .sha512, .md5 or SHA256SUMS)",
                ))
                .high()
                .timeout(4),
            );
            return;
        }
        let (operation, report) = VerifyChecksums::new(files);
        let id = self.submit_with(
            operation,
            JobName::new(gettext("Verify checksums"), gettext("Verified checksums")),
            side,
            Vec::new(),
            None,
            false,
            false,
        );
        self.checksum_reports.borrow_mut().insert(id, report);
    }

    /// Called when job `id` has finished: opens the results if it was a
    /// verification that ran to the end. True when the results were shown (the
    /// generic completion toast is then not needed).
    pub(super) fn checksum_job_finished(self: &Rc<Self>, id: JobId, outcome: &Outcome) -> bool {
        let Some(report) = self.checksum_reports.borrow_mut().remove(&id) else {
            return false;
        };
        if !matches!(outcome, Outcome::Ok | Outcome::Partial { .. }) {
            return false;
        }
        let Some(window) = self.window.upgrade() else {
            return false;
        };
        let report = report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        show_results(&window, &report);
        // Translators: shown in the "Quit lcmd?" question after a job has ended with something to read.
        crate::window::quit::job_unseen(gettext(
            "A finished file operation has results to look at.",
        ));
        true
    }
}

/// The status as a short word for the list.
fn status_word(status: &VerifyStatus) -> String {
    match status {
        // Translators: a verified file whose checksum matches (as in "sha256sum -c").
        VerifyStatus::Ok => gettext("OK"),
        // Translators: a verified file whose checksum does not match.
        VerifyStatus::Failed { .. } => gettext("Failed"),
        // Translators: a listed file that does not exist.
        VerifyStatus::Missing => gettext("Missing"),
        // Translators: a listed file that is a folder, not a file.
        VerifyStatus::NotAFile => gettext("Not a file"),
        // Translators: a listed file that could not be read.
        VerifyStatus::Unreadable(_) => gettext("Unreadable"),
        // Translators: a line of a checksum file that cannot be used.
        VerifyStatus::Invalid(_) => gettext("Invalid line"),
    }
}

fn status_tooltip(item: &VerifyItem) -> String {
    let detail = match &item.status {
        VerifyStatus::Failed { expected, actual } => {
            // Translators: {expected} and {actual} are hexadecimal digests.
            gettext("Expected {expected}\nActual {actual}")
                .fill(&[("expected", expected), ("actual", actual)])
        }
        VerifyStatus::Unreadable(message) => message.clone(),
        VerifyStatus::Invalid(reason) => reason.describe(),
        _ => String::new(),
    };
    // Translators: {file} is the name of a checksum file, {line} a line number in it.
    let source = gettext("{file}, line {line}").fill(&[
        ("file", &location_name(&item.checksum_file)),
        ("line", &item.line),
    ]);
    if detail.is_empty() {
        source
    } else {
        format!("{detail}\n{source}")
    }
}

fn status_class(status: &VerifyStatus) -> &'static str {
    match status {
        VerifyStatus::Ok => "success",
        VerifyStatus::Failed { .. } => "error",
        _ => "warning",
    }
}

/// Opens the results dialog for `report`.
#[allow(clippy::too_many_lines)]
fn show_results(window: &LcmdWindow, report: &VerifyReport) {
    let counts = report.counts();
    let (dialog, content) = dialog(window, &gettext("Checksum results"));
    content.set_widget_name("checksum-results-dialog");
    dialog.set_content_width(crate::dialogs::dialog_defaults::LARGE_WIDTH);
    dialog.set_content_height(520);
    let headline = gtk::Label::new(Some(&if report.all_ok() {
        ngettext("The file is OK", "All {n} files are OK", counts.ok as u64)
    } else {
        gettext("Some files do not match their checksums")
    }));
    headline.set_xalign(0.0);
    headline.add_css_class("heading");
    content.append(&headline);
    let summary = gtk::Label::new(Some(
        &gettext("{ok} OK · {failed} failed · {missing} missing · {problems} other problems").fill(
            &[
                ("ok", &counts.ok),
                ("failed", &counts.failed),
                ("missing", &counts.missing),
                ("problems", &counts.problems),
            ],
        ),
    ));
    summary.set_widget_name("checksum-summary");
    summary.set_xalign(0.0);
    summary.add_css_class("dim-label");
    content.append(&summary);

    let items: Rc<Vec<VerifyItem>> = Rc::new(report.items.clone());
    let visible: Rc<RefCell<Vec<usize>>> = Rc::new(RefCell::new(Vec::new()));
    let model = gtk::StringList::new(&[]);
    let refill = {
        let items = items.clone();
        let visible = visible.clone();
        let model = model.clone();
        move |only_problems: bool| {
            let shown: Vec<usize> = (0..items.len())
                .filter(|&index| !(only_problems && items[index].status.is_ok()))
                .collect();
            let names: Vec<&str> = shown
                .iter()
                .map(|&index| items[index].name.as_str())
                .collect();
            visible.borrow_mut().clone_from(&shown);
            model.splice(0, model.n_items(), &names);
        }
    };
    refill(false);

    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, object| {
        let Some(item) = object.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let status = gtk::Label::new(None);
        status.set_width_chars(12);
        status.set_xalign(0.0);
        let name = gtk::Label::new(None);
        name.set_xalign(0.0);
        name.set_hexpand(true);
        name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        row.append(&status);
        row.append(&name);
        item.set_child(Some(&row));
    });
    {
        let items = items.clone();
        let visible = visible.clone();
        factory.connect_bind(move |_, object| {
            let Some(item) = object.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let Some(row) = item.child().and_downcast::<gtk::Box>() else {
                return;
            };
            let (Some(status), Some(name)) = (
                row.first_child().and_downcast::<gtk::Label>(),
                row.last_child().and_downcast::<gtk::Label>(),
            ) else {
                return;
            };
            let Some(result) = visible
                .borrow()
                .get(item.position() as usize)
                .and_then(|&index| items.get(index))
            else {
                return;
            };
            for class in ["success", "error", "warning"] {
                status.remove_css_class(class);
            }
            status.add_css_class(status_class(&result.status));
            status.set_label(&status_word(&result.status));
            name.set_label(&result.name);
            row.set_tooltip_text(Some(&status_tooltip(result)));
        });
    }
    let selection = gtk::SingleSelection::new(Some(model));
    let list = gtk::ListView::new(Some(selection), Some(factory));
    list.set_widget_name("checksum-results");
    list.set_tooltip_text(Some(&gettext("Verification results")));
    let scrolled = gtk::ScrolledWindow::new();
    scrolled.set_vexpand(true);
    scrolled.set_min_content_height(240);
    scrolled.set_child(Some(&list));
    content.append(&scrolled);

    let only_problems = gtk::CheckButton::with_label(&gettext("Only problems"));
    only_problems.set_widget_name("checksum-only-problems");
    only_problems.set_sensitive(!report.all_ok());
    only_problems.connect_toggled(move |button| refill(button.is_active()));
    let select = gtk::Button::with_label(&gettext("Select failed files"));
    select.set_widget_name("checksum-select-failed");
    select.set_sensitive(!report.failed_locations().is_empty());
    let close = gtk::Button::with_label(&gettext("Close"));
    content.append(&only_problems);
    let buttons = crate::dialogs::dialog_defaults::button_row();
    buttons.append(&select);
    buttons.append(&close);
    content.append(&buttons);
    {
        let dialog = dialog.downgrade();
        close.connect_clicked(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        });
    }
    {
        let dialog = dialog.downgrade();
        let weak = window.downgrade();
        let report = report.clone();
        select.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade() {
                select_failed(&window, &report);
            }
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        });
    }
    crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &close);
    dialog.present(Some(window));
}

/// Shows the folder of the failed files in a panel and marks them there (the
/// failed files that are in that folder itself).
fn select_failed(window: &LcmdWindow, report: &VerifyReport) {
    let failed = report.failed_locations();
    let Some(first_file) = report
        .items
        .iter()
        .find(|item| matches!(item.status, VerifyStatus::Failed { .. }))
    else {
        return;
    };
    let Some(folder) = lcmd_core::parent_location(&first_file.checksum_file) else {
        return;
    };
    let failed: Vec<Location> = failed
        .into_iter()
        .filter(|location| lcmd_core::parent_location(location).as_ref() == Some(&folder))
        .collect();
    window.show_result(&folder, failed.first().cloned());
    let weak = window.downgrade();
    let mut attempts = 0;
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let Some(window) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        attempts += 1;
        let state = window.state_snapshot();
        let tab = state.active_tab();
        if tab.location == folder && matches!(tab.load, lcmd_core::LoadState::Loaded { .. }) {
            let keys = tab
                .listing
                .entries
                .iter()
                .filter(|entry| failed.contains(&entry.location))
                .map(|entry| entry.key())
                .filter(|key| !tab.marks.contains(key))
                .collect();
            window.dispatch(Msg::ToggleMarks {
                side: state.active,
                keys,
            });
            return glib::ControlFlow::Break;
        }
        if attempts > 50 {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}
