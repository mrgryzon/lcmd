//! The result list of the search window: one row object per hit, the model
//! chain (store, type-ahead filter, sorting, selection), the columns and the
//! context menu.
//!
//! Rows are built on the search thread (names, the folder relative to the
//! search root, the lower-case key of the type-ahead filter); the window only
//! wraps them in an object and adds a whole batch with one model change.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::path::Path;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::{Entry, EntryKind, MatchSnippet, NameOrder};

use crate::i18n::gettext;

/// One search hit.
pub(crate) struct Row {
    pub entry: Entry,
    /// The file name.
    pub name: String,
    /// The folder holding it, relative to the folder searched when there is
    /// exactly one ("." for the folder itself), else the full path.
    pub folder: String,
    pub snippet: Option<MatchSnippet>,
    /// Lower case "name folder", what the type-ahead filter looks at.
    key: String,
}

impl Row {
    /// A row for `entry`; `roots` are the folders searched.
    pub(crate) fn new(entry: Entry, snippet: Option<MatchSnippet>, roots: &[String]) -> Self {
        let location = entry.location.to_string();
        let (name, full) = split_location(&location);
        // Without the `\\?\` of a name ending in a dot or space, which would
        // also keep the folder from being found below the root.
        let full = shown_folder(full);
        let folder = match roots {
            [root] => relative_folder(&full, root),
            _ => full,
        };
        let key = format!("{name} {folder}").to_lowercase();
        Self {
            entry,
            name,
            folder,
            snippet,
            key,
        }
    }

    /// The folder holding the hit, in full.
    pub(crate) fn full_folder(&self) -> String {
        split_location(&self.entry.location.to_string()).1
    }
}

fn is_separator(character: char) -> bool {
    character == '/' || cfg!(windows) && character == '\\'
}

/// Splits a location into its name and the folder holding it.
pub(crate) fn split_location(location: &str) -> (String, String) {
    match location.rsplit_once(is_separator) {
        Some((folder, name)) if !name.is_empty() => (
            name.to_owned(),
            if folder.is_empty() { "/" } else { folder }.to_owned(),
        ),
        _ => (location.to_owned(), String::new()),
    }
}

/// `folder` as the user writes it: without the verbatim prefix that Windows
/// needs to reach some names.
fn shown_folder(folder: String) -> String {
    match folder.strip_prefix(r"\\?\") {
        Some(rest) if cfg!(windows) => rest
            .strip_prefix(r"UNC\")
            .map_or_else(|| rest.to_owned(), |share| format!(r"\\{share}")),
        _ => folder,
    }
}

/// `folder` below `root` ("." for `root` itself); `folder` unchanged when it
/// is not below `root`.
pub(crate) fn relative_folder(folder: &str, root: &str) -> String {
    let root = root.trim_end_matches(is_separator);
    match folder.strip_prefix(root) {
        Some("") => ".".to_owned(),
        Some(rest) if rest.starts_with(is_separator) => rest[1..].to_owned(),
        _ => folder.to_owned(),
    }
}

/// Runs `with` on the row inside a list item's object.
fn with_row<T>(object: &glib::Object, with: impl FnOnce(&Row) -> T) -> Option<T> {
    object
        .downcast_ref::<glib::BoxedAnyObject>()
        .map(|boxed| with(&boxed.borrow::<Row>()))
}

/// The result list and its models.
pub(crate) struct Results {
    pub view: gtk::ColumnView,
    /// Every result, in the order found.
    pub store: gio::ListStore,
    pub selection: gtk::MultiSelection,
    filter_model: gtk::FilterListModel,
    filter_text: Rc<RefCell<String>>,
    filter: gtk::CustomFilter,
    match_column: gtk::ColumnViewColumn,
    /// Whether the Match column is wanted (a content search).
    pub has_matches: Cell<bool>,
}

impl Results {
    /// Sets up `view` with its columns and models.
    pub(crate) fn new(view: &gtk::ColumnView) -> Rc<Self> {
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let filter_text = Rc::new(RefCell::new(String::new()));
        let filter = {
            let text = filter_text.clone();
            gtk::CustomFilter::new(move |object| {
                let text = text.borrow();
                with_row(object, |row| row.key.contains(text.as_str())).unwrap_or(true)
            })
        };
        let filter_model = gtk::FilterListModel::new(Some(store.clone()), None::<gtk::Filter>);
        let sorted = gtk::SortListModel::new(Some(filter_model.clone()), view.sorter());
        sorted.set_incremental(true);
        let selection = gtk::MultiSelection::new(Some(sorted));
        view.set_model(Some(&selection));
        view.append_column(&name_column());
        view.append_column(&folder_column());
        view.append_column(&size_column());
        view.append_column(&modified_column());
        let match_column = match_column();
        view.append_column(&match_column);
        crate::appearance::name_order::resort_on_change(view);
        Rc::new(Self {
            view: view.clone(),
            store,
            selection,
            filter_model,
            filter_text,
            filter,
            match_column,
            has_matches: Cell::new(false),
        })
    }

    /// Adds a batch of rows with one model change.
    pub(crate) fn append(&self, rows: Vec<Row>) {
        if rows.is_empty() {
            return;
        }
        let objects: Vec<glib::BoxedAnyObject> =
            rows.into_iter().map(glib::BoxedAnyObject::new).collect();
        self.store.splice(self.store.n_items(), 0, &objects);
    }

    /// Removes every result.
    pub(crate) fn clear(&self) {
        self.store.remove_all();
    }

    /// Shows the Match column when the search looked into files.
    pub(crate) fn set_has_matches(&self, wanted: bool) {
        self.has_matches.set(wanted);
        self.match_column.set_visible(wanted);
    }

    /// How many results there are (before the type-ahead filter).
    pub(crate) fn total(&self) -> u32 {
        self.store.n_items()
    }

    /// How many results are shown (after the type-ahead filter).
    pub(crate) fn shown(&self) -> u32 {
        self.selection.n_items()
    }

    /// Shows only the results whose name or folder contains `text` (ignoring
    /// case); empty shows all.
    pub(crate) fn set_filter_text(&self, text: &str) {
        let text = text.trim().to_lowercase();
        let old = self.filter_text.replace(text.clone());
        if text.is_empty() {
            self.filter_model.set_filter(None::<&gtk::Filter>);
        } else if self.filter_model.filter().is_none() {
            self.filter_model.set_filter(Some(&self.filter));
        } else {
            self.filter.changed(if text.starts_with(&old) {
                gtk::FilterChange::MoreStrict
            } else if old.starts_with(&text) {
                gtk::FilterChange::LessStrict
            } else {
                gtk::FilterChange::Different
            });
        }
    }

    /// The selected rows' entries, in list order.
    pub(crate) fn selected(&self) -> Vec<Entry> {
        let bitset = self.selection.selection();
        (0..bitset.size())
            .filter_map(|index| u32::try_from(index).ok())
            .map(|index| bitset.nth(index))
            .filter_map(|position| self.selection.item(position))
            .filter_map(|object| with_row(&object, |row| row.entry.clone()))
            .collect()
    }

    /// The entry of the row that Enter, F3 and F4 act on: the first selected.
    pub(crate) fn current(&self) -> Option<Entry> {
        let bitset = self.selection.selection();
        if bitset.is_empty() {
            return None;
        }
        let object = self.selection.item(bitset.minimum())?;
        with_row(&object, |row| row.entry.clone())
    }

    /// Every result's entry, in the order found.
    pub(crate) fn all(&self) -> Vec<Entry> {
        (0..self.store.n_items())
            .filter_map(|position| self.store.item(position))
            .filter_map(|object| with_row(&object, |row| row.entry.clone()))
            .collect()
    }

    /// Selects and focuses the first row when nothing is selected, then moves
    /// the keyboard focus to the list.
    pub(crate) fn focus(&self) {
        if self.shown() > 0 && self.selection.selection().is_empty() {
            self.selection.select_item(0, true);
        }
        self.view.grab_focus();
    }
}

fn column(
    title: &str,
    factory: &gtk::SignalListItemFactory,
    sorter: Option<&gtk::CustomSorter>,
    expand: bool,
) -> gtk::ColumnViewColumn {
    let column = gtk::ColumnViewColumn::new(Some(title), Some(factory.clone()));
    column.set_expand(expand);
    column.set_resizable(true);
    column.set_sorter(sorter);
    column
}

fn label_factory(
    xalign: f32,
    ellipsize: gtk::pango::EllipsizeMode,
    bind: impl Fn(&Row, &gtk::Label) + 'static,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let label = gtk::Label::new(None);
        label.set_xalign(xalign);
        label.set_ellipsize(ellipsize);
        item.set_child(Some(&label));
    });
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        if let (Some(object), Some(label)) =
            (item.item(), item.child().and_downcast::<gtk::Label>())
        {
            with_row(&object, |row| bind(row, &label));
        }
    });
    factory
}

fn sorter(compare: impl Fn(&Row, &Row) -> Ordering + 'static) -> gtk::CustomSorter {
    gtk::CustomSorter::new(move |a, b| {
        with_row(a, |a| with_row(b, |b| compare(a, b)))
            .flatten()
            .unwrap_or(Ordering::Equal)
            .into()
    })
}

fn name_column() -> gtk::ColumnViewColumn {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        content.append(&gtk::Image::new());
        let label = gtk::Label::new(None);
        label.set_xalign(0.0);
        label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        content.append(&label);
        item.set_child(Some(&content));
    });
    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let (Some(object), Some(content)) = (item.item(), item.child()) else {
            return;
        };
        let (Some(image), Some(label)) = (
            content.first_child().and_downcast::<gtk::Image>(),
            content.last_child().and_downcast::<gtk::Label>(),
        ) else {
            return;
        };
        with_row(&object, |row| {
            let directory = matches!(row.entry.kind, EntryKind::Dir);
            crate::appearance::kept_icons::show(
                &image,
                &crate::panel::entry_object::icon_for_kind(&row.name, directory, false),
            );
            label.set_label(&row.name);
        });
    });
    column(
        &gettext("Name"),
        &factory,
        Some(&sorter(|a, b| {
            NameOrder::current().compare_names(&a.name, &b.name, true)
        })),
        true,
    )
}

fn folder_column() -> gtk::ColumnViewColumn {
    let factory = label_factory(0.0, gtk::pango::EllipsizeMode::Start, |row, label| {
        label.set_label(&row.folder);
        label.set_tooltip_text(Some(&row.full_folder()));
    });
    column(
        &gettext("Folder"),
        &factory,
        Some(&sorter(|a, b| {
            NameOrder::current().compare_paths(Path::new(&a.folder), Path::new(&b.folder))
        })),
        true,
    )
}

fn size_column() -> gtk::ColumnViewColumn {
    let factory = label_factory(1.0, gtk::pango::EllipsizeMode::None, |row, label| {
        label.set_label(&match row.entry.kind {
            EntryKind::Dir => String::new(),
            _ => row
                .entry
                .size
                .map_or_else(String::new, crate::appearance::size_format::format),
        });
    });
    let column = column(
        &gettext("Size"),
        &factory,
        Some(&sorter(|a, b| a.entry.size.cmp(&b.entry.size))),
        false,
    );
    column.set_fixed_width(90);
    column
}

fn modified_column() -> gtk::ColumnViewColumn {
    let factory = label_factory(0.0, gtk::pango::EllipsizeMode::None, |row, label| {
        label.set_label(
            &row.entry
                .modified
                .and_then(crate::appearance::date_format::format_system_time)
                .unwrap_or_default(),
        );
    });
    let column = column(
        &gettext("Modified"),
        &factory,
        Some(&sorter(|a, b| a.entry.modified.cmp(&b.entry.modified))),
        false,
    );
    column.set_fixed_width(150);
    column
}

/// The text of the first match with the matched part in bold.
pub(crate) fn match_markup(snippet: &MatchSnippet) -> String {
    let text = &snippet.text;
    match snippet
        .range
        .as_ref()
        .filter(|range| text.is_char_boundary(range.start) && text.is_char_boundary(range.end))
    {
        Some(range) => format!(
            "{}<b>{}</b>{}",
            glib::markup_escape_text(&text[..range.start]),
            glib::markup_escape_text(&text[range.clone()]),
            glib::markup_escape_text(&text[range.end..])
        ),
        None => glib::markup_escape_text(text).to_string(),
    }
}

fn match_column() -> gtk::ColumnViewColumn {
    let factory = label_factory(0.0, gtk::pango::EllipsizeMode::End, |row, label| {
        label.set_use_markup(true);
        if let Some(snippet) = &row.snippet {
            label.set_markup(&match_markup(snippet));
            label.set_tooltip_text(Some(&snippet.text));
        } else {
            label.set_label("");
            label.set_tooltip_text(None);
        }
    });
    let column = column(&gettext("Match"), &factory, None, true);
    column.set_visible(false);
    column
}

/// The names of the rows of a result model, in its order (tests).
#[cfg(test)]
pub(crate) fn names_of(model: &impl IsA<gio::ListModel>) -> Vec<String> {
    (0..model.n_items())
        .filter_map(|index| model.item(index))
        .filter_map(|object| with_row(&object, |row| row.name.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An open search window follows the sort settings.
    #[test]
    #[ignore = "requires a graphical display and a dedicated GTK thread"]
    fn results_sort_again_when_the_order_of_names_changes() {
        gtk::init().expect("run with a graphical display");
        let order = |ignore_case| {
            crate::appearance::name_order::apply(&lcmd_core::PanelsConfig {
                sort_ignore_case: ignore_case,
                sort_by_language: false,
                ..lcmd_core::PanelsConfig::default()
            });
        };
        order(true);
        let view = gtk::ColumnView::new(None::<gtk::MultiSelection>);
        let results = Results::new(&view);
        let row = |name: &str| {
            let entry = Entry {
                name: name.into(),
                location: lcmd_core::Location::local(format!("/tmp/{name}")),
                kind: EntryKind::File,
                size: None,
                modified: None,
                created: None,
                attrs: lcmd_core::Attrs::default(),
                content_type: None,
                extra: lcmd_core::Properties::default(),
            };
            Row::new(entry, None, &[])
        };
        results.append(vec![row("B"), row("a")]);
        let column = view
            .columns()
            .item(0)
            .and_downcast::<gtk::ColumnViewColumn>();
        view.sort_by_column(column.as_ref(), gtk::SortType::Ascending);
        let shown = || {
            let context = glib::MainContext::default();
            while context.pending() {
                context.iteration(false);
            }
            names_of(&results.selection)
        };
        assert_eq!(shown(), ["a", "B"]);
        order(false);
        assert_eq!(shown(), ["B", "a"]);
        order(true);
        assert_eq!(shown(), ["a", "B"]);
    }

    #[test]
    fn locations_split_into_name_and_folder() {
        assert_eq!(
            split_location("/home/a/b.txt"),
            ("b.txt".to_owned(), "/home/a".to_owned())
        );
        assert_eq!(
            split_location("/b.txt"),
            ("b.txt".to_owned(), "/".to_owned())
        );
        assert_eq!(split_location("b.txt"), ("b.txt".to_owned(), String::new()));
    }

    #[test]
    fn folders_are_relative_to_the_root_only_below_it() {
        assert_eq!(relative_folder("/r/a/b", "/r"), "a/b");
        assert_eq!(relative_folder("/r", "/r/"), ".");
        assert_eq!(
            relative_folder("/rx/a", "/r"),
            "/rx/a",
            "a sibling is not below"
        );
        assert_eq!(relative_folder("/other", "/r"), "/other");
    }

    #[test]
    fn the_match_is_marked_and_escaped() {
        let snippet = MatchSnippet {
            text: "a <b> & c".into(),
            range: Some(2..5),
        };
        assert_eq!(match_markup(&snippet), "a <b>&lt;b&gt;</b> &amp; c");
        let hex = MatchSnippet {
            text: "0x1F".into(),
            range: None,
        };
        assert_eq!(match_markup(&hex), "0x1F");
    }
}
