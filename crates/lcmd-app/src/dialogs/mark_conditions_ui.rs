//! The "More conditions" section of the select / unselect dialog: size,
//! modification date and attribute conditions besides the name pattern.
//!
//! The widgets read and write a [`MarkConditionsConfig`] (the text as typed);
//! validation and matching are core's (`lcmd_core::mark_conditions`).

use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::mark_conditions::{
    ConditionError, ConditionProblem, MarkConditionsConfig, MarkKind, Tri,
};

use crate::i18n::{gettext, pgettext};

pub(crate) struct ConditionsUi {
    pub(crate) expander: gtk::Expander,
    min_size: gtk::Entry,
    max_size: gtk::Entry,
    min_date: gtk::Entry,
    max_date: gtk::Entry,
    last_days: gtk::Entry,
    hidden: gtk::DropDown,
    readonly: gtk::DropDown,
    executable: gtk::DropDown,
    symlink: gtk::DropDown,
    kind: gtk::DropDown,
    reset: gtk::Button,
}

fn tri_dropdown() -> gtk::DropDown {
    gtk::DropDown::from_strings(&[
        &pgettext("condition", "Any"),
        &pgettext("condition", "Yes"),
        &pgettext("condition", "No"),
    ])
}

fn condition_entry(placeholder: &str, name: &str) -> gtk::Entry {
    let entry = gtk::Entry::builder()
        .hexpand(true)
        .placeholder_text(placeholder)
        .build();
    entry.set_widget_name(name);
    entry
}

impl ConditionsUi {
    pub(crate) fn new() -> Self {
        let size_hint = gettext("e.g. 10 KiB");
        let date_hint = gettext("YYYY-MM-DD");
        let min_size = condition_entry(&size_hint, "mark-min-size");
        let max_size = condition_entry(&size_hint, "mark-max-size");
        let min_date = condition_entry(&date_hint, "mark-min-date");
        let max_date = condition_entry(&date_hint, "mark-max-date");
        let last_days = condition_entry(&gettext("Number of days"), "mark-last-days");
        let hidden = tri_dropdown();
        let readonly = tri_dropdown();
        let executable = tri_dropdown();
        let symlink = tri_dropdown();
        let kind = gtk::DropDown::from_strings(&[
            &gettext("Files and folders"),
            &gettext("Files only"),
            &gettext("Folders only"),
        ]);
        for (widget, name) in [
            (&hidden, "mark-hidden"),
            (&readonly, "mark-readonly"),
            (&executable, "mark-executable"),
            (&symlink, "mark-symlink"),
            (&kind, "mark-kind"),
        ] {
            widget.set_widget_name(name);
        }
        let reset = gtk::Button::with_mnemonic(&gettext("Re_set conditions"));
        reset.set_halign(gtk::Align::End);
        reset.set_widget_name("mark-reset");

        let grid = gtk::Grid::builder()
            .row_spacing(6)
            .column_spacing(12)
            .margin_top(6)
            .build();
        let rows: [(String, &gtk::Widget); 10] = [
            (gettext("Size at l_east"), min_size.upcast_ref()),
            (gettext("Size at m_ost"), max_size.upcast_ref()),
            (gettext("Modified _after"), min_date.upcast_ref()),
            (gettext("Modified _before"), max_date.upcast_ref()),
            (gettext("In the last _N days"), last_days.upcast_ref()),
            (gettext("_Hidden"), hidden.upcast_ref()),
            (gettext("_Read-only"), readonly.upcast_ref()),
            (gettext("E_xecutable"), executable.upcast_ref()),
            (gettext("Symbolic l_ink"), symlink.upcast_ref()),
            (gettext("_Type"), kind.upcast_ref()),
        ];
        for (row, (label, widget)) in (0..).zip(rows) {
            let label = gtk::Label::builder()
                .label(label)
                .use_underline(true)
                .xalign(0.0)
                .mnemonic_widget(widget)
                .build();
            grid.attach(&label, 0, row, 1, 1);
            grid.attach(widget, 1, row, 1, 1);
        }
        grid.attach(&reset, 1, 10, 1, 1);
        let hint = gtk::Label::builder()
            .label(gettext(
                "Sizes accept K, M, G and T (powers of 1024). Folders match a size condition only after their size has been calculated. Dates are in UTC.",
            ))
            .wrap(true)
            .xalign(0.0)
            .build();
        hint.add_css_class("dim-label");
        hint.add_css_class("caption");
        grid.attach(&hint, 0, 11, 2, 1);

        let expander = gtk::Expander::builder()
            .label(gettext("_More conditions"))
            .use_underline(true)
            .child(&grid)
            .build();
        expander.set_widget_name("mark-more");
        Self {
            expander,
            min_size,
            max_size,
            min_date,
            max_date,
            last_days,
            hidden,
            readonly,
            executable,
            symlink,
            kind,
            reset,
        }
    }

    /// The remembered values go in; the section opens when one is set, so
    /// conditions in force are never hidden.
    pub(crate) fn set(&self, config: &MarkConditionsConfig) {
        self.min_size.set_text(&config.min_size);
        self.max_size.set_text(&config.max_size);
        self.min_date.set_text(&config.min_date);
        self.max_date.set_text(&config.max_date);
        self.last_days.set_text(&config.last_days);
        self.hidden.set_selected(config.hidden.index());
        self.readonly.set_selected(config.readonly.index());
        self.executable.set_selected(config.executable.index());
        self.symlink.set_selected(config.symlink.index());
        self.kind.set_selected(config.kind.index());
        if !config.is_empty() {
            self.expander.set_expanded(true);
        }
    }

    pub(crate) fn config(&self) -> MarkConditionsConfig {
        MarkConditionsConfig {
            min_size: self.min_size.text().trim().to_owned(),
            max_size: self.max_size.text().trim().to_owned(),
            min_date: self.min_date.text().trim().to_owned(),
            max_date: self.max_date.text().trim().to_owned(),
            last_days: self.last_days.text().trim().to_owned(),
            hidden: Tri::from_index(self.hidden.selected()),
            readonly: Tri::from_index(self.readonly.selected()),
            executable: Tri::from_index(self.executable.selected()),
            symlink: Tri::from_index(self.symlink.selected()),
            kind: MarkKind::from_index(self.kind.selected()),
        }
    }

    /// Runs `changed` whenever a condition changes or is reset.
    pub(crate) fn connect_changed(self: &Rc<Self>, changed: impl Fn() + 'static) {
        let changed = Rc::new(changed);
        for entry in [
            &self.min_size,
            &self.max_size,
            &self.min_date,
            &self.max_date,
            &self.last_days,
        ] {
            let changed = changed.clone();
            entry.connect_changed(move |_| changed());
        }
        for dropdown in [
            &self.hidden,
            &self.readonly,
            &self.executable,
            &self.symlink,
            &self.kind,
        ] {
            let changed = changed.clone();
            dropdown.connect_selected_notify(move |_| changed());
        }
        let ui = Rc::downgrade(self);
        self.reset.connect_clicked(move |_| {
            if let Some(ui) = ui.upgrade() {
                ui.set(&MarkConditionsConfig::default());
            }
        });
    }

    /// Marks the fields with a problem and clears the others.
    pub(crate) fn show_errors(&self, errors: &[ConditionError]) {
        for (name, entry) in [
            ("min_size", &self.min_size),
            ("max_size", &self.max_size),
            ("min_date", &self.min_date),
            ("max_date", &self.max_date),
            ("last_days", &self.last_days),
        ] {
            if errors.iter().any(|error| error.field == name) {
                entry.add_css_class("error");
            } else {
                entry.remove_css_class("error");
            }
        }
    }
}

/// The sentence for a problem.
pub(crate) fn problem_text(problem: ConditionProblem) -> String {
    match problem {
        ConditionProblem::BadSize => {
            gettext("Enter a size such as 500, 10 KiB or 1.5 M, or leave the field empty")
        }
        ConditionProblem::BadDate => gettext("Use the date format YYYY-MM-DD"),
        ConditionProblem::BadDays => {
            gettext("Enter a whole number of days, or leave the field empty")
        }
        ConditionProblem::SizeOrder => gettext("The maximum size is below the minimum"),
        ConditionProblem::DateOrder => gettext("The latest date is before the earliest"),
    }
}
