//! The "Action" drop-down of the questions about a taken name ("already
//! exists" and "Name already taken"): what is done with the item. It decides
//! what the dialog's third button answers (next to Abort and Skip) and whether
//! a new name can be typed.

use std::cell::Cell;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::{Blocked, ConflictOffers};

use super::QuestionDialog;
use crate::dialogs::name_field;
use crate::i18n::{gettext, pgettext};

const ACTION: &str = "conflict-action";
const NAME: &str = "conflict-name";
const ALL: &str = "conflict-all";

/// The responses and labels of the actions offered for one conflict, in the
/// order of the drop-down.
pub(super) fn choices(offers: ConflictOffers) -> Vec<(&'static str, String)> {
    let mut choices = vec![
        (
            "overwrite",
            if offers.folders {
                // Translators: choice of the "Folder already exists" question: the two folders are merged and files of the same name are replaced. Also the label of a button.
                gettext("Merge and overwrite")
            } else {
                gettext("Overwrite")
            },
        ),
        ("newer", gettext("Overwrite if newer")),
    ];
    if offers.sizes {
        choices.push(("smaller", gettext("Overwrite if smaller")));
        choices.push(("larger", gettext("Overwrite if larger")));
    }
    if offers.same.is_some() {
        // Translators: answer of the "already exists" question and choice of "When files conflict": leave out a file that has the size and the modification date of the one there; the contents are not compared, and files that differ are asked about.
        choices.push(("same", gettext("Skip if same size and date")));
    }
    if offers.resume {
        // Translators: answer of the "already exists" question: the file at the destination is the beginning of a copy that stopped; copy the rest of the source after it.
        choices.push(("resume", gettext("Resume")));
    }
    let [rename, existing] = both_renames();
    choices.push(rename);
    if offers.rename_existing {
        choices.push(existing);
    }
    choices
}

/// The actions of "Name already taken", where nothing can be replaced. An
/// item that is itself what is there cannot be renamed out of its own way.
pub(super) fn renames(why: Blocked) -> Vec<(&'static str, String)> {
    let mut renames: Vec<_> = both_renames().into();
    if why == Blocked::Itself {
        renames.truncate(1);
    }
    renames
}

fn both_renames() -> [(&'static str, String); 2] {
    [
        ("rename", gettext("Rename")),
        // Translators: answer of the "already exists" question: give the file that is already at the destination another name and write the new file under the original name.
        ("rename_existing", gettext("Rename existing")),
    ]
}

/// Puts the drop-down with `preselected` above the name field `rename` of
/// `extra`.
pub(super) fn add(
    extra: &gtk::Box,
    rename: &gtk::Entry,
    choices: &[(&str, String)],
    preselected: &str,
) {
    let labels: Vec<&str> = choices.iter().map(|(_, label)| label.as_str()).collect();
    let action = gtk::DropDown::from_strings(&labels);
    action.set_widget_name(ACTION);
    // Translators: caption of the drop-down of the "already exists" question that chooses what is done: overwrite, resume, rename and so on.
    let title = pgettext("already exists", "Action");
    crate::a11y::label(&action, &title);
    let selected = choices.iter().position(|(id, _)| *id == preselected);
    action.set_selected(
        selected
            .and_then(|index| u32::try_from(index).ok())
            .unwrap_or(0),
    );
    let row = gtk::Box::new(gtk::Orientation::Vertical, 6);
    row.append(&crate::dialogs::dialog_defaults::caption(&title, &action));
    row.append(&action);
    extra.insert_child_after(&row, rename.prev_sibling().as_ref());
    rename.set_widget_name(NAME);
    if let Some(apply) = extra.last_child() {
        apply.set_widget_name(ALL);
    }
}

/// Keeps the third button, the name field and the answer of Enter in line with
/// the drop-down and the typed name. `fallback` is what Enter answers unless a
/// name was typed for a rename: never an overwrite.
pub(super) fn watch(alert: &QuestionDialog, rename: &gtk::Entry, fallback: &'static str) {
    let Some(action) = find::<gtk::DropDown>(alert, ACTION) else {
        return;
    };
    let error = name_field::error_label("conflict-name-error");
    // Around the error text, to hide it with a choice that takes no name. It
    // is visible only with a text: an empty box would still take its spacing.
    let problem = gtk::Box::new(gtk::Orientation::Vertical, 0);
    problem.append(&error);
    if let Some(extra) = rename.parent().and_downcast::<gtk::Box>() {
        extra.insert_child_after(&problem, Some(rename));
    }
    rename.set_activates_default(true);
    let valid = Rc::new(Cell::new(true));
    let update: Rc<dyn Fn()> = Rc::new({
        let alert = alert.downgrade();
        let action = action.downgrade();
        let rename = rename.downgrade();
        let problem = problem.downgrade();
        let error = error.downgrade();
        let valid = valid.clone();
        move || {
            let (Some(alert), Some(action), Some(rename), Some(problem), Some(error)) = (
                alert.upgrade(),
                action.upgrade(),
                rename.upgrade(),
                problem.upgrade(),
                error.upgrade(),
            ) else {
                return;
            };
            let offered = choices_of(&alert);
            let Some(id) = offered.get(action.selected() as usize) else {
                return;
            };
            let renames = id.starts_with("rename");
            alert.choose_response(id);
            alert.set_response_enabled(id, !renames || valid.get());
            rename.set_sensitive(renames);
            problem.set_visible(renames && error.get_visible());
            let typed = renames && !rename.text().is_empty();
            alert.set_default_response(Some(if typed { id.as_str() } else { fallback }));
        }
    });
    name_field::watch(
        rename,
        &error,
        |name| {
            // Blank is the automatic name.
            (!name.is_empty())
                .then(|| lcmd_core::name_problem(name, None, false))
                .flatten()
        },
        {
            let update = update.clone();
            move |is_valid| {
                valid.set(is_valid);
                update();
            }
        },
    );
    error.connect_visible_notify({
        let update = update.clone();
        move |_| update()
    });
    action.connect_selected_notify(move |_| update());
}

/// The responses the drop-down of `alert` offers, in its order.
pub(crate) fn choices_of(alert: &QuestionDialog) -> Vec<String> {
    let Some(labels) = alert.chosen_labels() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut child = labels.first_child();
    while let Some(current) = child {
        child = current.next_sibling();
        if let Some(name) = labels.page(&current).name() {
            found.push(name.to_string());
        }
    }
    found
}

/// Chooses `response` in the drop-down, as the user does.
#[cfg(test)]
pub(crate) fn choose(alert: &QuestionDialog, response: &str) {
    let index = choices_of(alert)
        .iter()
        .position(|id| id == response)
        .unwrap_or_else(|| panic!("{response} is offered"));
    find::<gtk::DropDown>(alert, ACTION)
        .expect("the action drop-down")
        .set_selected(u32::try_from(index).unwrap());
}

/// What was chosen and typed in a question that is shown again in another
/// window.
pub(super) struct Form {
    action: u32,
    name: String,
    all: bool,
}

impl Form {
    pub(super) fn of(alert: &QuestionDialog) -> Option<Self> {
        Some(Self {
            action: find::<gtk::DropDown>(alert, ACTION)?.selected(),
            name: find::<gtk::Entry>(alert, NAME)?.text().to_string(),
            all: find::<gtk::CheckButton>(alert, ALL)?.is_active(),
        })
    }

    pub(super) fn restore(&self, alert: &QuestionDialog) {
        if let Some(action) = find::<gtk::DropDown>(alert, ACTION) {
            action.set_selected(self.action);
        }
        if let Some(name) = find::<gtk::Entry>(alert, NAME) {
            name.set_text(&self.name);
        }
        if let Some(all) = find::<gtk::CheckButton>(alert, ALL) {
            all.set_active(self.all);
        }
    }
}

/// The widget called `name` in the extra content of `alert`.
fn find<W: IsA<gtk::Widget>>(alert: &QuestionDialog, name: &str) -> Option<W> {
    let mut pending = vec![alert.extra_child()?];
    while let Some(widget) = pending.pop() {
        if widget.widget_name() == name {
            return widget.downcast().ok();
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            pending.push(current);
        }
    }
    None
}
