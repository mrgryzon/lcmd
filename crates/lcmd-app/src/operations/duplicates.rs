//! "Find duplicates": the options dialog, the job and the arrival of its result.
//! The search is `lcmd_core::duplicates`; the result is shown by
//! `crate::tools::duplicates_view`.

use super::JobName;
use lcmd_core::EntryKind;
use lcmd_core::duplicates::{Criteria, DEFAULT_MIN_SIZE, DuplicateOptions, FindDuplicates};

#[allow(clippy::wildcard_imports)]
use super::*;

/// A running search: where its result goes.
pub(super) struct Run {
    report: lcmd_core::duplicates::SharedReport,
    side: Side,
    origin: Location,
    criteria: Criteria,
}

/// The dialog's choices that are kept for the next time (this session only).
#[derive(Clone, Debug, Default)]
struct Form {
    name_and_size: bool,
    include_empty: bool,
    min_kib: u32,
}

thread_local! {
    static LAST: RefCell<Form> = RefCell::new(Form::default());
}

const MAX_MIN_KIB: f64 = 1_000_000_000.0;

/// What is searched in the panel on `side`: the marked folders and files, else
/// the folder shown. In a listing that stands for a folder (search results, a
/// branch or usage view, earlier duplicates) the folder it stands for.
struct Where {
    roots: Vec<Location>,
    /// The folder the search starts from (where leaving the results goes).
    folder: Location,
    /// How the dialog names it.
    text: String,
}

fn real_folder(location: &Location) -> Option<Location> {
    if matches!(location, Location::Virtual { .. }) {
        crate::panel::results_view::origin(location)
    } else {
        Some(location.clone())
    }
}

fn searched_in(window: &LcmdWindow, side: Side) -> Option<Where> {
    let folder = real_folder(&window.location(side))?;
    // Marks are what the user picked; a virtual listing's marks are results.
    let marked: Vec<Location> = if matches!(window.location(side), Location::Virtual { .. }) {
        Vec::new()
    } else {
        window.with_active_tab(side, |tab| {
            tab.listing
                .entries
                .iter()
                .filter(|entry| tab.marks.contains(&entry.key()))
                // Links are never followed, so a marked link is nothing to search.
                .filter(|entry| matches!(entry.kind, EntryKind::Dir | EntryKind::File))
                .map(|entry| entry.location.clone())
                .collect()
        })
    };
    if marked.is_empty() {
        let text = folder.to_string();
        return Some(Where {
            roots: vec![folder.clone()],
            folder,
            text,
        });
    }
    let text = ngettext("1 marked item", "{n} marked items", marked.len() as u64);
    Some(Where {
        roots: marked,
        folder,
        text,
    })
}

impl Operations {
    /// Asks what to search and how, then looks for duplicate files as a job.
    #[allow(clippy::too_many_lines)]
    pub fn find_duplicates(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if window.refuse_denied_action("find-duplicates") {
            return;
        }
        let side = window.active();
        let Some(here) = searched_in(&window, side) else {
            window.notify(
                crate::window::notice::Notice::new(gettext(
                    "Open a folder to search for duplicates",
                ))
                .high()
                .timeout(4),
            );
            return;
        };
        let last = LAST.with(|last| last.borrow().clone());
        let show_hidden = window.with_active_tab(side, |tab| tab.filter.show_hidden);

        // The options scroll when the window is shorter than the form (a
        // 1280x800 screen at 150 %); the buttons stay in view below them.
        let (dialog, options, footer) = crate::dialogs::dialog_defaults::scrolled_form(
            &gettext("Find duplicates"),
            crate::dialogs::dialog_defaults::WIDE_FORM_WIDTH,
        );
        dialog.set_widget_name("duplicates-dialog");

        let place = adw::ActionRow::new();
        // The folder is text, not markup.
        place.set_use_markup(false);
        place.set_title(&gettext("Search in"));
        place.set_subtitle(&here.text);
        place.set_subtitle_selectable(true);
        place.set_widget_name("duplicates-dialog-where");
        let where_group = adw::PreferencesGroup::new();
        where_group.set_title(&gettext("Where to look"));
        where_group.set_description(Some(&gettext("Subfolders are always searched")));
        where_group.add(&place);

        let compare = adw::ComboRow::new();
        compare.set_title(&gettext("Compare by"));
        compare.set_subtitle(&gettext(
            "Same name and size reads no files, so it is fast but can match different files",
        ));
        compare.set_widget_name("duplicates-dialog-compare");
        compare.set_model(Some(&gtk::StringList::new(&[
            &gettext("Same content"),
            &gettext("Same name and size"),
        ])));
        compare.set_selected(u32::from(last.name_and_size));
        crate::dialogs::dialog_defaults::show_whole_choice(&compare);
        let empty = adw::SwitchRow::new();
        empty.set_title(&gettext("Include empty files"));
        empty.set_subtitle(&gettext("Every empty file equals every other one"));
        empty.set_widget_name("duplicates-dialog-empty");
        empty.set_active(last.include_empty);
        let minimum = adw::SpinRow::with_range(0.0, MAX_MIN_KIB, 1.0);
        minimum.set_title(&gettext("Ignore files smaller than"));
        minimum.set_subtitle(&gettext("In KiB; 0 looks at every file"));
        minimum.set_widget_name("duplicates-dialog-minimum");
        minimum.set_value(f64::from(last.min_kib));
        let hidden = adw::SwitchRow::new();
        hidden.set_title(&gettext("Include hidden files"));
        hidden.set_widget_name("duplicates-dialog-hidden");
        hidden.set_active(show_hidden);
        let options_group = adw::PreferencesGroup::new();
        options_group.set_title(&gettext("What counts"));
        options_group.set_margin_top(12);
        for row in [
            compare.upcast_ref::<gtk::Widget>(),
            empty.upcast_ref(),
            minimum.upcast_ref(),
            hidden.upcast_ref(),
        ] {
            options_group.add(row);
        }
        // Name and size read nothing (fast), and an empty file shares both.
        {
            let empty = empty.clone();
            let update = move |row: &adw::ComboRow| {
                empty.set_subtitle(&if row.selected() == 1 {
                    gettext("Empty files of the same name count as duplicates")
                } else {
                    gettext("Every empty file equals every other one")
                });
            };
            compare.connect_selected_notify(update);
        }

        let cancel = gtk::Button::with_label(&gettext("Cancel"));
        cancel.set_widget_name("duplicates-dialog-cancel");
        let start = gtk::Button::with_label(&gettext("Find"));
        start.set_widget_name("duplicates-dialog-start");
        start.add_css_class("suggested-action");
        let buttons = crate::dialogs::dialog_defaults::button_row();
        buttons.append(&cancel);
        buttons.append(&start);

        options.append(&where_group);
        options.append(&options_group);
        footer.append(&buttons);

        {
            let dialog = dialog.downgrade();
            cancel.connect_clicked(move |_| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.close();
                }
            });
        }
        {
            let this = self.clone();
            let dialog = dialog.downgrade();
            let compare = compare.clone();
            start.connect_clicked(move |_| {
                let Some(dialog) = dialog.upgrade() else {
                    return;
                };
                let name_and_size = compare.selected() == 1;
                let include_empty = empty.is_active();
                let min_kib = minimum.value().round().clamp(0.0, MAX_MIN_KIB);
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let min_kib = min_kib as u32;
                LAST.with(|last| {
                    *last.borrow_mut() = Form {
                        name_and_size,
                        include_empty,
                        min_kib,
                    };
                });
                let mut options = DuplicateOptions::new(here.roots.clone());
                options.criteria = if name_and_size {
                    Criteria::NameAndSize
                } else {
                    Criteria::SameContent
                };
                options.min_size = if min_kib > 0 {
                    u64::from(min_kib) * 1024
                } else if include_empty {
                    0
                } else {
                    DEFAULT_MIN_SIZE
                };
                options.include_hidden = hidden.is_active();
                dialog.close();
                this.start_duplicate_search(options, side, here.folder.clone());
            });
        }
        crate::dialogs::dialog_defaults::set_dialog_default(&dialog, &start);
        // "Search in" only shows the folder; start on the first choice.
        crate::dialogs::dialog_defaults::initial_focus(&dialog, &compare);
        dialog.present(Some(&window));
    }

    /// Starts the search as a job; the result arrives in [`Self::duplicates_job_finished`].
    pub(crate) fn start_duplicate_search(
        self: &Rc<Self>,
        options: DuplicateOptions,
        side: Side,
        origin: Location,
    ) {
        let criteria = options.criteria;
        let (operation, report) = FindDuplicates::new(options);
        let id = self.submit_with(
            operation,
            JobName::new(gettext("Find duplicates"), gettext("Found duplicate files")),
            side,
            Vec::new(),
            None,
            false,
            false,
        );
        self.duplicate_runs.borrow_mut().insert(
            id,
            Run {
                report,
                side,
                origin,
                criteria,
            },
        );
    }

    /// Called when job `id` has finished: shows the result when it was a duplicate
    /// search. True when the outcome was reported here (the generic toast is not
    /// needed); a cancelled search keeps the generic one.
    pub(super) fn duplicates_job_finished(self: &Rc<Self>, id: JobId, outcome: &Outcome) -> bool {
        let Some(run) = self.duplicate_runs.borrow_mut().remove(&id) else {
            return false;
        };
        let Some(window) = self.window.upgrade() else {
            return true;
        };
        let report = run
            .report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let unreadable: Vec<String> = report
            .unreadable
            .iter()
            .map(|error| format!("{}: {}", error.location, error.message.plain()))
            .collect();
        match outcome {
            Outcome::Ok => {
                let summary = report.summary();
                let skipped = unreadable.len();
                crate::panel::results_view::forget_unreachable(&window);
                let location = crate::tools::duplicates_view::register(
                    &window.registry(),
                    report.entries(),
                    crate::tools::duplicates_view::ResultsInfo {
                        origin: run.origin,
                        summary,
                        unreadable,
                        files_seen: report.files_seen,
                        criteria: run.criteria,
                    },
                );
                let active = window.active();
                window.dispatch(Msg::SwitchActiveTo(run.side));
                window.dispatch(Msg::Navigate(location));
                if active != run.side {
                    window.dispatch(Msg::SwitchActiveTo(active));
                }
                // The progress window's closing leaves the focus on some button
                // of the window; the keys of the result (Esc, Ctrl+R) need the list.
                if active == run.side && !window.dialog_is_open() {
                    window.focus_active_panel();
                }
                let mut text = crate::tools::duplicates_view::summary_text(summary);
                if skipped > 0 {
                    text.push_str(" · ");
                    text.push_str(&crate::tools::duplicates_view::skipped_text(skipped));
                }
                window.notify(crate::window::notice::Notice::new(text).anywhere());
                true
            }
            Outcome::NoMatches => {
                let mut text = gettext("No duplicate files found");
                if !unreadable.is_empty() {
                    text.push_str(" · ");
                    text.push_str(&crate::tools::duplicates_view::skipped_text(
                        unreadable.len(),
                    ));
                }
                window.notify(crate::window::notice::Notice::new(text).anywhere());
                true
            }
            Outcome::Failed(error) => {
                // Translators: toast when the search for duplicate files could not run; {error} is the reason.
                let text = gettext("Could not search for duplicates: {error}")
                    .fill(&[("error", &super::failure_details::short_failure(error))]);
                crate::a11y::announce(&window, &text);
                let mut notice = crate::window::notice::Notice::new(text).anywhere();
                // Translators: the name of the job that looks for duplicate files.
                let title = gettext("Find duplicates");
                if let Some(failure) = super::failure_details::Failure::of(&title, outcome) {
                    notice = super::failure_details::Failure::attach(Rc::new(failure), notice);
                }
                window.notify(notice);
                true
            }
            _ => false,
        }
    }
}
