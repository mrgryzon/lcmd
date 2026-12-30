//! The dialog of "Add column…" in the View modes group: the columns a view does
//! not show, in groups, with a search field. Choosing one adds it at once.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::optional_columns::{ColumnGroup, OPTIONAL_COLUMNS};
use lcmd_core::{ViewModeConfig, custom_column_view_id, view_shows_column};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::dialog_defaults::FORM_WIDTH;
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;

/// A column the dialog offers.
struct Offer {
    id: String,
    title: String,
    description: String,
}

/// A heading and the columns under it.
struct Group {
    title: String,
    offers: Vec<Offer>,
}

/// The columns `mode` does not show, by group.
fn offers(window: &LcmdWindow, mode: &ViewModeConfig) -> Vec<Group> {
    let mut groups: Vec<Group> = ColumnGroup::ALL
        .into_iter()
        .map(|group| Group {
            title: group.title(),
            offers: OPTIONAL_COLUMNS
                .iter()
                .filter(|column| column.group == group && !view_shows_column(mode, column.id))
                .map(|column| Offer {
                    id: column.id.to_owned(),
                    title: column.title(),
                    description: column.description(),
                })
                .collect(),
        })
        .collect();
    let definitions = window.config_snapshot().custom_columns;
    let mut own: Vec<Offer> = crate::panel::custom_columns::current()
        .iter()
        .map(|custom| (custom_column_view_id(&custom.id), custom))
        .filter(|(view_id, _)| !view_shows_column(mode, view_id))
        .map(|(view_id, custom)| {
            let template = definitions
                .iter()
                .find(|definition| definition.id == custom.id)
                .map_or("", |definition| definition.template.as_str());
            Offer {
                id: view_id,
                title: custom.title.clone(),
                // Translators: {template} is what the user wrote for a custom column.
                description: gettext("Your template: {template}").fill(&[("template", &template)]),
            }
        })
        .collect();
    own.sort_by_cached_key(|offer| offer.title.to_lowercase());
    groups.push(Group {
        title: gettext("Custom columns"),
        offers: own,
    });
    groups.retain(|group| !group.offers.is_empty());
    groups
}

/// Whether every word of `query` is in one of `texts`.
fn matches(query: &str, texts: &[&str]) -> bool {
    let text = texts.join("\n").to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| text.contains(word))
}

struct Row {
    row: adw::ActionRow,
    /// What the search looks into.
    text: [String; 3],
}

struct Chooser {
    search: gtk::SearchEntry,
    groups: Vec<(adw::PreferencesGroup, Vec<Row>)>,
    /// The rows of columns added here; they are not offered any more.
    added: RefCell<Vec<adw::ActionRow>>,
    status: adw::StatusPage,
}

impl Chooser {
    fn shown(&self) -> Vec<adw::ActionRow> {
        self.groups
            .iter()
            .flat_map(|(_, rows)| rows)
            .filter(|row| row.row.get_visible())
            .map(|row| row.row.clone())
            .collect()
    }

    /// Shows the columns that match the search and are not added yet.
    fn filter(&self) {
        let query = self.search.text();
        let added = self.added.borrow();
        let mut any = false;
        let mut left = false;
        for (group, rows) in &self.groups {
            let mut shown = false;
            for row in rows {
                let offered = !added.contains(&row.row);
                let [title, description, group] = &row.text;
                let visible = offered && matches(&query, &[title, description, group]);
                row.row.set_visible(visible);
                left |= offered;
                shown |= visible;
            }
            group.set_visible(shown);
            any |= shown;
        }
        self.status.set_visible(!any);
        if left {
            self.status.set_title(&gettext("No matching columns"));
            self.status
                .set_description(Some(&gettext("Try a different search.")));
            self.status.set_icon_name(Some("edit-find-symbolic"));
        } else {
            self.status.set_title(&gettext("Nothing to add"));
            self.status
                .set_description(Some(&gettext("This view shows every column already.")));
            self.status.set_icon_name(Some("object-select-symbolic"));
        }
    }

    /// Takes the added column's row out; the focus goes to its neighbour.
    fn take(&self, row: &adw::ActionRow) {
        let shown = self.shown();
        if let Some(index) = shown.iter().position(|other| other == row) {
            match shown
                .get(index + 1)
                .or_else(|| index.checked_sub(1).and_then(|index| shown.get(index)))
            {
                Some(next) => next.grab_focus(),
                None => self.search.grab_focus(),
            };
        }
        self.added.borrow_mut().push(row.clone());
        self.filter();
    }
}

/// Puts the groups and their rows into `content`, the status page last.
fn build_list(
    content: &gtk::Box,
    search: &gtk::SearchEntry,
    status: adw::StatusPage,
    found: Vec<Group>,
    add: impl Fn(&str) + 'static,
) -> Rc<Chooser> {
    let mut groups = Vec::new();
    let mut to_connect = Vec::new();
    for group in found {
        let widget = adw::PreferencesGroup::new();
        widget.set_title(&glib::markup_escape_text(&group.title));
        let mut rows = Vec::new();
        for offer in group.offers {
            let row = adw::ActionRow::new();
            row.set_use_markup(false);
            row.set_title(&offer.title);
            row.set_subtitle(&offer.description);
            row.set_subtitle_lines(3);
            row.set_widget_name(&offer.id);
            row.set_activatable(true);
            row.add_suffix(&gtk::Image::from_icon_name("list-add-symbolic"));
            widget.add(&row);
            to_connect.push((row.clone(), offer.id));
            rows.push(Row {
                row,
                text: [offer.title, offer.description, group.title.clone()],
            });
        }
        content.append(&widget);
        groups.push((widget, rows));
    }
    content.append(&status);
    let chooser = Rc::new(Chooser {
        search: search.clone(),
        groups,
        added: RefCell::default(),
        status,
    });
    chooser.filter();
    let add = Rc::new(add);
    for (row, id) in to_connect {
        let (chooser, add) = (Rc::downgrade(&chooser), add.clone());
        row.connect_activated(move |row| {
            let Some(chooser) = chooser.upgrade() else {
                return;
            };
            add(&id);
            // Translators: said when a column was added to a view; {column} is its title.
            let said = gettext("Added the column “{column}”.").fill(&[("column", &row.title())]);
            crate::a11y::announce(row.upcast_ref::<gtk::Widget>(), &said);
            chooser.take(row);
        });
    }
    chooser
}

/// The keys of the search field.
fn wire_search(search: &gtk::SearchEntry, dialog: &adw::Dialog, chooser: &Rc<Chooser>) {
    let weak = Rc::downgrade(chooser);
    search.connect_search_changed(move |_| {
        if let Some(chooser) = weak.upgrade() {
            chooser.filter();
        }
    });
    // Enter adds the first match, when something was typed.
    let weak = Rc::downgrade(chooser);
    search.connect_activate(move |search| {
        if let Some(chooser) = weak.upgrade()
            && !search.text().is_empty()
        {
            // The search may not have been applied yet.
            chooser.filter();
            if let Some(row) = chooser.shown().first() {
                row.emit_by_name::<()>("activated", &[]);
                search.grab_focus();
                search.select_region(0, -1);
            }
        }
    });
    // Escape clears the search first, then closes.
    let weak = dialog.downgrade();
    search.connect_stop_search(move |search| {
        if search.text().is_empty() {
            if let Some(dialog) = weak.upgrade() {
                dialog.close();
            }
        } else {
            search.set_text("");
        }
    });
    let down = gtk::EventControllerKey::new();
    // Before the text of the field, which keeps the key for its cursor.
    down.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(chooser);
    down.connect_key_pressed(move |_, key, _, _| {
        if key == gtk::gdk::Key::Down
            && let Some(chooser) = weak.upgrade()
            && let Some(row) = chooser.shown().first()
        {
            row.grab_focus();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    search.add_controller(down);
}

/// Shows the dialog for `mode`. `add` adds a column to the view; `closed` is
/// called when the dialog is gone.
pub(super) fn open(
    window: &LcmdWindow,
    mode: &ViewModeConfig,
    add: impl Fn(&str) + 'static,
    closed: impl Fn() + 'static,
) {
    let dialog = adw::Dialog::new();
    dialog.set_title(&gettext("Add column"));
    dialog.set_content_width(FORM_WIDTH);
    dialog.set_content_height(560);
    let search = gtk::SearchEntry::new();
    search.set_widget_name("column-chooser-search");
    search.set_placeholder_text(Some(&gettext("Search columns")));
    crate::a11y::label(&search, &gettext("Search columns"));
    let status = adw::StatusPage::new();
    status.add_css_class("compact");
    status.set_widget_name("column-chooser-status");
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.add_css_class("dialog-content");
    content.append(&search);

    let chooser = build_list(&content, &search, status, offers(window, mode), add);
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&content)
        .build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&scrolled));
    dialog.set_child(Some(&view));
    dialog.set_focus(Some(&search));

    wire_search(&search, &dialog, &chooser);

    // The dialog keeps the chooser as long as it exists.
    crate::dialogs::dialog_defaults::keep_in(&dialog, chooser);
    dialog.connect_closed(move |_| closed());
    dialog.present(Some(window));
}
