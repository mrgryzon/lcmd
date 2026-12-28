//! Fields a file name is typed in: why the name is refused, said at the field
//! while it is typed, and confirm kept off until it is not.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::vfs::{CaseSensitivity, FsInfo};
use lcmd_core::{Location, Side};

use crate::window::LcmdWindow;

/// What a new name in a folder is checked against: the rules of its file
/// system and the names its listing holds (never a lookup on the file system,
/// which would block on a server for every key).
#[derive(Default)]
pub(crate) struct NameContext {
    info: Option<FsInfo>,
    names: HashSet<String>,
}

impl NameContext {
    /// For a name in `folder`, shown by `side`; nothing is known about a
    /// folder the panel does not show (a row of a branch view).
    pub(crate) fn of(window: &LcmdWindow, side: Side, folder: Option<&Location>) -> Self {
        if folder != Some(&window.location(side)) {
            return Self::default();
        }
        let info = window.panel_fs_info(side).map(|info| (*info).clone());
        let case = info.as_ref().map(|info| info.traits.case);
        let names = window
            .listed_names(side)
            .iter()
            .map(|name| fold(&name.to_string_lossy(), case))
            .collect();
        Self { info, names }
    }

    /// The rules of the folder's file system, when known.
    pub(crate) fn info(&self) -> Option<&FsInfo> {
        self.info.as_ref()
    }

    /// Whether the folder lists an entry that `name` would name. `old` is the
    /// entry being renamed: a change of its case alone is no clash.
    pub(crate) fn taken(&self, name: &str, old: Option<&str>) -> bool {
        let case = self.info.as_ref().map(|info| info.traits.case);
        let folded = fold(name, case);
        old.is_none_or(|old| name != old && folded != fold(old, case))
            && self.names.contains(&folded)
    }

    /// Why `name` cannot be the name of an entry there ([`lcmd_core::name_problem`]);
    /// an unchanged name is never refused.
    pub(crate) fn problem(&self, name: &str, old: Option<&str>) -> Option<String> {
        if old == Some(name) {
            return None;
        }
        lcmd_core::name_problem(name, self.info(), self.taken(name, old))
    }
}

fn fold(name: &str, case: Option<CaseSensitivity>) -> String {
    match case {
        Some(CaseSensitivity::Insensitive | CaseSensitivity::InsensitivePreserving) => {
            name.to_lowercase()
        }
        _ => name.to_owned(),
    }
}

/// The label under a name field, hidden until there is something to say.
pub(crate) fn error_label(widget_name: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .accessible_role(gtk::AccessibleRole::Alert)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .max_width_chars(40)
        .visible(false)
        .build();
    label.set_widget_name(widget_name);
    label.add_css_class("error");
    label
}

/// Shows `problem` (or nothing) at `entry`.
pub(crate) fn show(entry: &gtk::Entry, label: &gtk::Label, problem: Option<&str>) {
    label.set_label(problem.unwrap_or_default());
    label.set_visible(problem.is_some());
    if problem.is_some() {
        entry.add_css_class("error");
        entry.update_state(&[gtk::accessible::State::Invalid(
            gtk::AccessibleInvalidState::True,
        )]);
        entry.update_relation(&[gtk::accessible::Relation::ErrorMessage(&[
            label.upcast_ref()
        ])]);
    } else {
        entry.remove_css_class("error");
        entry.reset_state(gtk::AccessibleState::Invalid);
        entry.reset_relation(gtk::AccessibleRelation::ErrorMessage);
    }
}

/// Checks `entry` with `check` now and on every change: `confirm` gets whether
/// the name can be taken. An empty field nothing was typed in yet is not
/// scolded.
pub(crate) fn watch(
    entry: &gtk::Entry,
    label: &gtk::Label,
    check: impl Fn(&str) -> Option<String> + 'static,
    confirm: impl Fn(bool) + 'static,
) {
    let typed = Rc::new(Cell::new(!entry.text().is_empty()));
    let apply = {
        let label = label.clone();
        move |entry: &gtk::Entry| {
            let text = entry.text();
            let problem = check(&text);
            confirm(problem.is_none());
            let shown = problem.filter(|_| typed.get() || !text.is_empty());
            typed.set(typed.get() || !text.is_empty());
            show(entry, &label, shown.as_deref());
        }
    };
    apply(entry);
    entry.connect_changed(apply);
}
