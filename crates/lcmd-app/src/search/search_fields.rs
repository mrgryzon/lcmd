//! The widgets of the search bar and of the filters popover: reading the
//! options out of them and writing them back, the inline error display, the
//! chips of the active filters and the recent name patterns.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::n_;
use lcmd_core::{Pattern, PatternKind};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::i18n::{Fill, gettext};
use crate::search::search_form::{self, Chip, ContentMode, Filter, Form, Problem};

/// Widget ids of the text fields that can carry an error: the three entries of
/// the search bar and the rows of the filters popover.
pub(super) const FIELD_ROWS: [&str; 10] = [
    "root",
    "extra_roots",
    "mask",
    "content",
    "exclude",
    "min_size",
    "max_size",
    "min_date",
    "max_date",
    "depth",
];

pub(crate) fn widget<T: glib::prelude::IsA<glib::Object>>(builder: &gtk::Builder, id: &str) -> T {
    builder
        .object(id)
        .unwrap_or_else(|| panic!("missing search UI object {id}"))
}

/// The text of an entry of the search bar or an entry row of the popover.
pub(super) fn text(builder: &gtk::Builder, id: &str) -> String {
    widget::<gtk::Editable>(builder, id).text().to_string()
}

pub(super) fn set_text(builder: &gtk::Builder, id: &str, value: &str) {
    let field = widget::<gtk::Editable>(builder, id);
    if field.text() != value {
        field.set_text(value);
    }
}

fn switch(builder: &gtk::Builder, id: &str) -> bool {
    widget::<adw::SwitchRow>(builder, id).is_active()
}

fn combo(builder: &gtk::Builder, id: &str) -> u32 {
    widget::<adw::ComboRow>(builder, id).selected()
}

/// Reads every option out of the widgets.
pub(crate) fn read_form(builder: &gtk::Builder) -> Form {
    Form {
        root: text(builder, "root").trim().to_owned(),
        extra_roots: text(builder, "extra_roots"),
        name: text(builder, "mask"),
        name_regex: widget::<gtk::DropDown>(builder, "name_mode").selected() == 1,
        match_case: switch(builder, "case_sensitive"),
        content: text(builder, "content"),
        content_mode: ContentMode::from_index(
            widget::<gtk::DropDown>(builder, "content_mode").selected(),
        ),
        whole_word: switch(builder, "whole_word"),
        encoding: combo(builder, "encoding"),
        exclude: text(builder, "exclude"),
        comment: text(builder, "comment"),
        min_size: text(builder, "min_size"),
        max_size: text(builder, "max_size"),
        min_date: text(builder, "min_date"),
        max_date: text(builder, "max_date"),
        depth: text(builder, "depth"),
        kind: combo(builder, "kind"),
        hidden: combo(builder, "hidden"),
        readonly: combo(builder, "readonly"),
        follow: switch(builder, "follow"),
        archives: switch(builder, "archives"),
        one_file_system: switch(builder, "one_file_system"),
    }
}

/// Puts `form` into the widgets.
pub(super) fn write_form(builder: &gtk::Builder, form: &Form) {
    for (id, value) in [
        ("root", &form.root),
        ("extra_roots", &form.extra_roots),
        ("mask", &form.name),
        ("content", &form.content),
        ("exclude", &form.exclude),
        ("comment", &form.comment),
        ("min_size", &form.min_size),
        ("max_size", &form.max_size),
        ("min_date", &form.min_date),
        ("max_date", &form.max_date),
        ("depth", &form.depth),
    ] {
        set_text(builder, id, value);
    }
    widget::<gtk::DropDown>(builder, "name_mode").set_selected(u32::from(form.name_regex));
    widget::<gtk::DropDown>(builder, "content_mode").set_selected(form.content_mode.index());
    for (id, value) in [
        ("case_sensitive", form.match_case),
        ("whole_word", form.whole_word),
        ("follow", form.follow),
        ("archives", form.archives),
        ("one_file_system", form.one_file_system),
    ] {
        widget::<adw::SwitchRow>(builder, id).set_active(value);
    }
    for (id, value) in [
        ("encoding", form.encoding),
        ("kind", form.kind),
        ("hidden", form.hidden),
        ("readonly", form.readonly),
    ] {
        widget::<adw::ComboRow>(builder, id).set_selected(value);
    }
}

/// Shows the problems of the current options: inline errors under the search
/// bar, the error style on the offending fields, and the first other problem
/// in the status line. Returns whether the options are usable.
pub(super) fn show_problems(builder: &gtk::Builder, running: bool) -> bool {
    let problems = read_form(builder).to_query().err().unwrap_or_default();
    let message = |field: &str| {
        problems
            .iter()
            .find(|problem| problem.field == field)
            .map(|problem: &Problem| problem.message.clone())
    };
    for id in FIELD_ROWS {
        let row = widget::<gtk::Widget>(builder, id);
        if message(id).is_some() {
            row.add_css_class("error");
        } else {
            row.remove_css_class("error");
        }
    }
    for (label, field, prefix) in [
        ("name_error", "mask", n_!("Invalid file name pattern")),
        ("content_error", "content", n_!("Invalid text pattern")),
    ] {
        let label: gtk::Label = widget(builder, label);
        let found = message(field);
        label.set_visible(found.is_some());
        label.set_label(
            &found
                // Translators: an error label under a search field; {what} is
                // "Invalid file name pattern" or similar, {reason} the detail.
                .map(|text| {
                    gettext("{what}: {reason}")
                        .fill(&[("what", &gettext(prefix)), ("reason", &text)])
                })
                .unwrap_or_default(),
        );
    }
    let status: gtk::Label = widget(builder, "status");
    let other = problems
        .iter()
        .find(|problem| !matches!(problem.field, "mask" | "content"));
    if let Some(other) = other {
        if !running {
            status.set_label(&other.message);
            status.add_css_class("error");
        }
    } else if status.has_css_class("error") {
        status.remove_css_class("error");
        status.set_label(&gettext("Ready"));
    }
    if !running {
        widget::<gtk::Button>(builder, "start").set_sensitive(problems.is_empty());
    }
    problems.is_empty()
}

/// Shows the filters that are set as removable chips under the search bar.
/// `last` remembers what is shown, so typing in a field that has no chip does
/// not rebuild them.
pub(super) fn refresh_chips(builder: &gtk::Builder, last: &RefCell<Vec<Chip>>) {
    let chips = read_form(builder).chips();
    if *last.borrow() == chips {
        return;
    }
    let area: adw::WrapBox = widget(builder, "chips");
    while let Some(child) = area.first_child() {
        area.remove(&child);
    }
    for chip in &chips {
        area.append(&chip_widget(builder, chip));
    }
    area.set_visible(!chips.is_empty());
    *last.borrow_mut() = chips;
}

fn chip_widget(builder: &gtk::Builder, chip: &Chip) -> gtk::Widget {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    content.add_css_class("search-chip");
    let label = gtk::Label::new(Some(&chip.label));
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.set_max_width_chars(40);
    content.append(&label);
    let remove = gtk::Button::from_icon_name("window-close-symbolic");
    remove.add_css_class("flat");
    remove.add_css_class("circular");
    remove.set_tooltip_text(Some(&gettext("Remove this filter")));
    remove.update_property(&[gtk::accessible::Property::Label(
        // Translators: the name of a button; {filter} is the filter it removes,
        // for example "Files only".
        &gettext("Remove filter {filter}").fill(&[("filter", &chip.label)]),
    )]);
    let filter = chip.filter;
    let builder = builder.downgrade();
    remove.connect_clicked(move |_| {
        if let Some(builder) = builder.upgrade() {
            remove_filter(&builder, filter);
        }
    });
    content.append(&remove);
    content.upcast()
}

/// Puts one filter back to its default in the widgets.
pub(super) fn remove_filter(builder: &gtk::Builder, filter: Filter) {
    let mut form = read_form(builder);
    form.clear_filter(filter);
    write_form(builder, &form);
}

pub(super) fn rebuild_recents(builder: &gtk::Builder) {
    let list: gtk::ListBox = widget(builder, "recents_list");
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    let recents = search_form::prefs().recent_names;
    let row = |text: &str| {
        let label = gtk::Label::new(Some(text));
        label.set_xalign(0.0);
        label.set_margin_start(6);
        label.set_margin_end(6);
        label.set_margin_top(4);
        label.set_margin_bottom(4);
        label
    };
    if recents.is_empty() {
        let placeholder = row(&gettext("No recent patterns"));
        placeholder.add_css_class("dim-label");
        list.append(&placeholder);
        if let Some(row) = list.row_at_index(0) {
            row.set_activatable(false);
            row.set_selectable(false);
            // A note, not a choice: not a Tab stop.
            row.set_focusable(false);
        }
        return;
    }
    for pattern in &recents {
        let label = match (pattern.kind, pattern.case_sensitive) {
            // Translators: an entry of the recent search patterns; {pattern} is the
            // pattern text. "regex" means regular expression.
            (PatternKind::Glob, false) => gettext("{pattern}"),
            (PatternKind::Glob, true) => gettext("{pattern} (match case)"),
            (PatternKind::Regex, false) => gettext("regex: {pattern}"),
            (PatternKind::Regex, true) => gettext("regex: {pattern} (match case)"),
        };
        list.append(&row(&label.fill(&[("pattern", &pattern.text)])));
    }
    list.append(&row(&gettext("Clear recent patterns")));
}

pub(super) fn apply_recent(builder: &gtk::Builder, pattern: &Pattern) {
    set_text(builder, "mask", &pattern.text);
    widget::<gtk::DropDown>(builder, "name_mode")
        .set_selected(u32::from(pattern.kind == PatternKind::Regex));
    widget::<adw::SwitchRow>(builder, "case_sensitive").set_active(pattern.case_sensitive);
}

/// Connects `changed` to every widget whose value is part of the options.
pub(super) fn on_any_change(builder: &gtk::Builder, changed: &Rc<dyn Fn()>) {
    for id in FIELD_ROWS {
        let changed = changed.clone();
        widget::<gtk::Editable>(builder, id).connect_changed(move |_| changed());
    }
    for id in ["name_mode", "content_mode"] {
        let changed = changed.clone();
        widget::<gtk::DropDown>(builder, id).connect_selected_notify(move |_| changed());
    }
    for id in [
        "case_sensitive",
        "whole_word",
        "follow",
        "archives",
        "one_file_system",
    ] {
        let changed = changed.clone();
        widget::<adw::SwitchRow>(builder, id).connect_active_notify(move |_| changed());
    }
    for id in ["encoding", "kind", "hidden", "readonly"] {
        let changed = changed.clone();
        widget::<adw::ComboRow>(builder, id).connect_selected_notify(move |_| changed());
    }
}
