pub(crate) mod custom_columns;
pub(crate) mod folder_sizes;
#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;
pub(crate) mod interactions;
pub(crate) mod panel_actions;
pub(crate) mod results_check;
pub(crate) mod results_view;
pub(crate) mod shell_icons;
pub(crate) mod thumbnails;

pub mod column_view;
mod diagnosis_page;
pub mod entry_object;
pub mod folder_size;
pub(crate) mod marked_cursor;
mod miller;
mod usage_bar;

pub(crate) mod key_routing;
#[cfg(test)]
mod marked_geometry;
#[cfg(test)]
mod scroll_smoke;

mod accessors;
mod column_fit;
mod columns;
// Windows names cannot hold control characters.
#[cfg(all(test, unix))]
#[path = "tests/control_name_tests.rs"]
mod control_name_tests;
mod editing;
#[cfg(test)]
#[path = "tests/extension_in_name_tests.rs"]
mod extension_in_name_tests;
#[cfg(test)]
#[path = "tests/location_title_tests.rs"]
mod location_title_tests;
#[cfg(test)]
#[path = "tests/mnemonic_tests.rs"]
mod mnemonic_tests;
mod pages;
#[cfg(test)]
#[path = "tests/parent_row_tests.rs"]
mod parent_row_tests;
mod render;
mod scroll;
mod tab_slot;
#[cfg(test)]
#[path = "tests/unit_tests.rs"]
mod tests;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use lcmd_core::{ColorRuleConfig, EntryKey, LoadState, Location, Mask, TabState, n_};
use libadwaita as adw;

pub(crate) use self::entry_object::EntryObject;
pub(crate) use self::tab_slot::TabSlot;
use crate::i18n::gettext;

static EXTENSION_SEPARATE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Apply `general.extension_display`: `true` for `separate` (Name without the
/// extension, Ext column), `false` for `in_name` (full name, Ext hidden).
pub(crate) fn set_extension_display(mode: lcmd_core::ExtensionDisplay) {
    EXTENSION_SEPARATE.store(mode.is_separate(), std::sync::atomic::Ordering::Relaxed);
}

/// How long a read runs before the panel says so instead of showing an empty
/// list.
const LOADING_DELAY: Duration = Duration::from_millis(300);

/// The read the panel waits for: one that shows nothing yet (a cached listing
/// shown meanwhile is something).
fn loading_key(tab: &TabState) -> Option<(u64, u64)> {
    (matches!(tab.load, LoadState::Loading { .. })
        && tab.fresh.is_none()
        && tab.listing.entries.is_empty())
    .then_some((tab.id, tab.listing.generation))
}

/// What the loading page says: a disk image, one of its partitions or an archive.
fn loading_title(location: &Location) -> String {
    use lcmd_core::vfs::archive::{LoadingKind, loading_kind};
    let Location::Archive { container, inner } = location else {
        return gettext("Reading…");
    };
    let name = match &**container {
        Location::Local(path) => path.file_name(),
        Location::Archive { inner, .. } => inner.0.file_name(),
        _ => None,
    }
    .map(|name| name.to_string_lossy().to_lowercase());
    match loading_kind(
        name.as_deref().unwrap_or_default(),
        inner.0.as_os_str().is_empty(),
    ) {
        LoadingKind::Archive => gettext("Reading archive…"),
        LoadingKind::DiskImage => gettext("Reading disk image…"),
        LoadingKind::Partition => gettext("Reading partition…"),
        LoadingKind::Unknown => gettext("Reading…"),
    }
}

/// The comment of the item under the cursor of `tab`, if it has one.
fn cursor_comment(tab: &TabState) -> Option<String> {
    let key = tab.cursor.as_ref()?;
    tab.comments
        .as_deref()?
        .get_os(&key.name)
        .map(str::to_owned)
}

fn extension_separate() -> bool {
    EXTENSION_SEPARATE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether the column `id` is shown, given its visibility in the view mode.
fn column_shown(id: &str, configured: bool, separate: bool) -> bool {
    configured
        && (id != "ext" || separate)
        && (id != lcmd_core::git::COLUMN_ID || crate::tools::git_view::enabled())
}

/// Whether Name rows drop their extension: only while the Ext column is shown,
/// so no information is lost when the view mode hides Ext.
fn names_split(ext_configured: Option<bool>, separate: bool) -> bool {
    separate && ext_configured == Some(true)
}

/// The first label inside `widget`.
fn find_label(widget: &gtk::Widget) -> Option<gtk::Label> {
    let mut child = widget.first_child();
    while let Some(current) = child {
        if let Ok(label) = current.clone().downcast::<gtk::Label>() {
            return Some(label);
        }
        if let Some(label) = find_label(&current) {
            return Some(label);
        }
        child = current.next_sibling();
    }
    None
}

/// A custom column of the view mode shown by a panel (see `crate::panel::custom_columns`).
struct CustomViewColumn {
    /// The id of the definition (without the `custom:` prefix).
    id: String,
    column: gtk::ColumnViewColumn,
    /// Why its template does not compile, shown as the header tooltip.
    error: Option<String>,
    /// Width at the last configuration or save, to find out whether the user resized it.
    baseline: Cell<i32>,
}

pub(crate) const COLUMN_IDS: [&str; 10] = [
    "name", "ext", "size", "modified", "attrs", "origin", "deleted", "git", "comment", "owner",
];
pub(crate) const ENTRY_COLOR_CLASSES: &[(&str, &str)] = &[
    ("entry-color-error", n_!("Red")),
    ("entry-color-warning", n_!("Orange")),
    ("entry-color-success", n_!("Green")),
    ("entry-color-accent", n_!("Blue")),
    ("entry-color-purple", n_!("Purple")),
];

#[derive(Clone)]
struct CompiledColorRule {
    mask: Mask,
    css_class: String,
}

fn compile_color_rules(rules: &[ColorRuleConfig]) -> Vec<CompiledColorRule> {
    rules
        .iter()
        .filter_map(|rule| {
            if rule.mask.trim().is_empty() {
                eprintln!("Ignoring entry color rule with an empty mask");
                return None;
            }
            if !ENTRY_COLOR_CLASSES
                .iter()
                .any(|(class, _)| *class == rule.css_class)
            {
                eprintln!(
                    "Ignoring entry color rule with unsupported CSS class {:?}",
                    rule.css_class
                );
                return None;
            }
            match Mask::parse(&rule.mask) {
                Ok(mask) => Some(CompiledColorRule {
                    mask,
                    css_class: rule.css_class.clone(),
                }),
                Err(error) => {
                    eprintln!(
                        "Ignoring entry color rule with invalid mask {:?}: {error}",
                        rule.mask
                    );
                    None
                }
            }
        })
        .collect()
}

fn color_class_for_entry(rules: &[CompiledColorRule], name: &str) -> String {
    rules
        .iter()
        .find(|rule| rule.mask.matches(name))
        .map_or_else(String::new, |rule| rule.css_class.clone())
}

/// Wires the signals of a tab view the panel has just made.
type TabSetup = Rc<dyn Fn(&PanelView)>;
type MarkClickHandler = Box<dyn Fn(EntryKey, gtk::gdk::ModifierType)>;
/// Name cells of the Full view (`false`) and of the Brief/Thumbnails grid
/// (`true`) are registered apart: both views bind every entry.
type NameKey = (bool, EntryKey);
/// The name cell of a ".." row and its list item.
type ParentCell = (glib::WeakRef<gtk::Stack>, glib::WeakRef<gtk::ListItem>);
/// An inline name editor of a recycled row: the item, its text and its selection
/// (or caret, as an empty range), to reopen the editor when the row is bound again.
type EditStash = (EntryKey, String, (i32, i32));
type RenameHandler = Box<dyn Fn(Arc<lcmd_core::Entry>, String, bool)>;
/// Why a typed text cannot be the new name of one entry.
pub(crate) type NameCheck = Box<dyn Fn(&str) -> Option<String>>;
type NameCheckFactory = Box<dyn Fn(&lcmd_core::Entry) -> NameCheck>;
/// Where and for what a context menu was requested: the clicked entry (`None`:
/// empty space, so the folder menu) and a point in the coordinates of `widget`.
pub(crate) type ContextClickHandler =
    Box<dyn Fn(Option<Arc<lcmd_core::Entry>>, &gtk::Widget, f64, f64, bool)>;

/// Where the last primary-button press landed, for the drag that may follow.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum Press {
    /// No press recorded since the last drag.
    #[default]
    None,
    /// A press on this entry, or on the parent row (`None`).
    On(Option<EntryKey>),
}

/// What the diagnosis page shows, for tests: its title, the rows (widget name
/// without the `diagnosis-` prefix, value) and whether Retry is visible.
#[cfg(test)]
pub(crate) type DiagnosisPageState = (String, Vec<(String, String)>, bool);

mod imp {
    #[allow(clippy::wildcard_imports)]
    use super::*;
    use gtk::subclass::widget::{CompositeTemplateClass, CompositeTemplateInitializingExt};

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(resource = "/io/github/mrgryzon/lcmd/ui/generated/panel.ui")]
    pub struct PanelView {
        #[template_child]
        pub navigation: TemplateChild<gtk::Box>,
        #[template_child]
        pub tab_bar: TemplateChild<adw::TabBar>,
        #[template_child]
        pub tab_view: TemplateChild<adw::TabView>,
        #[template_child]
        pub list_slot: TemplateChild<gtk::Stack>,
        #[template_child]
        pub empty_note: TemplateChild<gtk::Label>,
        #[template_child]
        pub content_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub error_page: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub retry_button: TemplateChild<gtk::Button>,
        /// The mnemonic letters of the two buttons, from their translated labels.
        pub elevate_key: Cell<Option<char>>,
        pub retry_key: Cell<Option<char>>,
        #[template_child]
        pub elevate_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub diagnosis_page: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub diagnosis_groups: TemplateChild<gtk::Box>,
        #[template_child]
        pub loading_page: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub loading_spinner: TemplateChild<libadwaita::Spinner>,
        #[template_child]
        pub loading_progress: TemplateChild<gtk::Label>,
        #[template_child]
        pub loading_waiting: TemplateChild<gtk::Label>,
        #[template_child]
        pub loading_cancel_button: TemplateChild<gtk::Button>,
        /// The (tab, generation) of a read that has not delivered entries yet,
        /// and whether its loading page is up (it appears only
        /// after [`LOADING_DELAY`], so quick listings do not flicker).
        pub loading_key: Cell<Option<(u64, u64)>>,
        pub loading_shown: Cell<bool>,
        #[template_child]
        pub diagnosis_copy_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub diagnosis_retry_button: TemplateChild<gtk::Button>,
        /// The details the diagnosis page shows (what "Copy details" copies).
        pub diagnosis: RefCell<Option<Arc<lcmd_core::vfs::archive::vdisk::VolumeDiagnosis>>>,
        #[template_child]
        pub status_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub space_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub spinner: TemplateChild<libadwaita::Spinner>,
        /// The files are being read for the sort order: the spinner turns.
        pub reading_fields: Cell<bool>,
        /// The folder is being listed, which turns it too.
        pub listing_busy: Cell<bool>,
        #[template_child]
        pub status_bar: TemplateChild<gtk::Box>,
        #[template_child]
        pub name_error: TemplateChild<gtk::Label>,
        #[template_child]
        pub filter_chip_bar: TemplateChild<gtk::Box>,
        #[template_child]
        pub filter_chip: TemplateChild<gtk::Box>,
        #[template_child]
        pub search_chip: TemplateChild<gtk::Box>,
        #[template_child]
        pub search_chip_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub search_chip_edit: TemplateChild<gtk::Button>,
        #[template_child]
        pub search_chip_refresh: TemplateChild<gtk::Button>,
        #[template_child]
        pub search_chip_clear: TemplateChild<gtk::Button>,
        #[template_child]
        pub filter_chip_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub filter_chip_edit: TemplateChild<gtk::Button>,
        #[template_child]
        pub filter_chip_clear: TemplateChild<gtk::Button>,
        #[template_child]
        pub quick_filter_bar: TemplateChild<gtk::Box>,
        #[template_child]
        pub quick_filter_entry: TemplateChild<gtk::Entry>,
        #[template_child]
        pub quick_filter_error: TemplateChild<gtk::Label>,
        pub model: OnceCell<gio::ListStore>,
        pub selection: OnceCell<gtk::SingleSelection>,
        pub view: OnceCell<gtk::ColumnView>,
        pub grid: OnceCell<gtk::GridView>,
        pub view_stack: OnceCell<gtk::Stack>,
        pub configured_mode: RefCell<String>,
        pub(super) color_rules: RefCell<Vec<CompiledColorRule>>,
        pub columns: OnceCell<Vec<gtk::ColumnViewColumn>>,
        /// The columns of the configured view mode (see `column_fit`).
        pub mode_columns: RefCell<Vec<lcmd_core::ColumnDef>>,
        /// The width of the panel that holds this list; 0 until laid out.
        pub panel_width: Cell<u32>,
        /// Called (on a panel host) when the width showed or hid columns.
        pub columns_fit_changed: RefCell<Option<Rc<dyn Fn()>>>,
        pub width_baseline: RefCell<Vec<i32>>,
        pub(super) custom_columns: RefCell<Vec<CustomViewColumn>>,
        /// Whether the active view mode shows the Ext column at the panel's width,
        /// before `general.extension_display`.
        pub ext_configured: Cell<Option<bool>>,
        /// Per column: the width computed from the font for a column that has no
        /// configured width (0 for Name and configured columns). A column is only
        /// recomputed while it still has this width, so user resizes stick.
        pub auto_widths: RefCell<Vec<i32>>,
        /// Per column: the automatic width in a wide panel and in a narrow one.
        pub column_widths: RefCell<Vec<(i32, i32)>>,
        /// How the columns give way to the Name column at the panel's width.
        pub column_fit: RefCell<lcmd_core::ColumnFit>,
        pub mark_click: RefCell<Option<MarkClickHandler>>,
        /// The row under the last primary-button press (`Press::On(None)` for the
        /// parent row). A drag that starts from it takes exactly that row.
        pub pressed_entry: RefCell<Press>,
        pub rename: RefCell<Option<RenameHandler>>,
        pub name_check: RefCell<Option<NameCheckFactory>>,
        pub context_click: RefCell<Option<ContextClickHandler>>,
        pub name_cells: RefCell<HashMap<NameKey, glib::WeakRef<gtk::Stack>>>,
        pub name_items: RefCell<HashMap<NameKey, glib::WeakRef<gtk::ListItem>>>,
        /// Whether the name cells have their editors, as they do from the first
        /// rename on, and until then the cells that wait for one.
        pub name_editors_made: Cell<bool>,
        pub cells_without_editor:
            RefCell<Vec<(glib::WeakRef<gtk::Stack>, glib::WeakRef<gtk::ListItem>)>>,
        /// The name cell of the ".." row, by view (grid or columns).
        pub parent_cells: RefCell<HashMap<bool, super::ParentCell>>,
        /// Text of an inline editor whose row was recycled, restored when the
        /// item's row is bound again.
        /// Location a pending rename will have: the cursor goes to it as soon
        /// as it is listed.
        pub follow_target: RefCell<Option<Location>>,
        pub edit_stash: RefCell<Option<EditStash>>,
        /// A restored editor has not got the keyboard focus back yet: the
        /// focus-leave of its recycled predecessor may still be delivered.
        pub edit_restoring: Cell<bool>,
        pub brief_mode: Cell<bool>,
        pub thumbnail_mode: Cell<bool>,
        pub(super) miller: super::miller::Miller,
        pub(super) usage: OnceCell<super::usage_bar::UsageBar>,
        /// Progress text of a disk usage scan started from this tab.
        pub(super) usage_scan: RefCell<Option<String>>,
        pub cache: RefCell<HashMap<EntryKey, EntryObject>>,
        /// The entries of the rows on show (without the parent row), in their
        /// order: a change of the folder is told apart from them.
        pub(super) shown: RefCell<Vec<Arc<lcmd_core::Entry>>>,
        pub folder_sizes: RefCell<folder_size::FolderSizes>,
        pub folder_size_notify: RefCell<Option<Rc<dyn Fn()>>>,
        pub location: RefCell<Option<Location>>,
        pub generation: Cell<u64>,
        /// Which list the last render showed: (Brief or thumbnails grid,
        /// thumbnails). A change is a view switch.
        pub shown_view: Cell<(bool, bool)>,
        /// The view was just switched and its list is not laid out yet, so
        /// where its rows seem to be is where they were before.
        pub switch_pending: Cell<bool>,
        /// Set when a new listing replaces the model; the list then has to be
        /// scrolled to the cursor once the cursor row has been populated.
        pub reveal_pending: Cell<bool>,
        /// Model position last scrolled to while `reveal_pending` was set.
        pub revealed_position: Cell<u32>,
        /// The folder shown was left before and its remembered scroll position
        /// has not been resolved yet (its listing is still being read).
        pub restore_pending: Cell<bool>,
        /// Model position of the row to put at the top of the list once the
        /// list is laid out (see `try_restore_top`).
        pub restore_top: Cell<Option<u32>>,
        /// The guard that keeps the list still while the cursor moves between
        /// rows in view (see `keep_frame_still`), and the number of the last
        /// one armed.
        pub still_guard: RefCell<Option<(gtk::Adjustment, glib::SignalHandlerId)>>,
        pub still_generation: Cell<u32>,
        /// The user scrolled the list since the cursor last moved: changes of
        /// the folder leave the list where it is (see `user_scrolled`).
        pub scrolled_away: Cell<bool>,
        /// Raised by every scroll of the user, so that a scroll position held
        /// for the next frames is given up.
        pub scroll_generation: Cell<u32>,
        pub rendering: Cell<bool>,
        /// The sort order the header arrow shows (the tab's sort key, ascending).
        pub sort_indicator: RefCell<Option<(lcmd_core::SortKey, bool)>>,
        pub show_parent: Cell<bool>,
        pub panel_host: Cell<bool>,
        /// The accessible name of the file lists ("Files in the left panel").
        pub list_label: RefCell<String>,
        /// The number of marked entries the last render saw (marks are
        /// announced to screen readers when they change).
        pub marked_seen: Cell<Option<(u64, usize)>>,
        /// The read the last render saw running, as tab and generation.
        pub read_seen: Cell<Option<(u64, u64)>>,
        /// Whether that read is of the folder that was on show already.
        pub rereading: Cell<bool>,
        /// The folder whose empty-folder sentence a screen reader was given,
        /// or was not to be given.
        pub note_said: RefCell<Option<lcmd_core::Location>>,
        /// The status line without the comment of the cursor item.
        pub status_base: RefCell<String>,
        /// Whether the status line has a tooltip without a comment (a note, Git).
        pub status_has_tip: Cell<bool>,
        pub tab_id: Cell<u64>,
        pub syncing_pages: Cell<bool>,
        pub closing_tab_id: Cell<Option<u64>>,
        /// On a panel host: what a tab view made later takes over.
        pub(super) tab_setup: RefCell<Option<super::TabSetup>>,
        pub status_bars_hidden: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PanelView {
        const NAME: &'static str = "PanelView";
        type Type = super::PanelView;
        type ParentType = gtk::Box;

        fn class_init(klass: &mut Self::Class) {
            crate::appearance::cover_picture::CoverArea::ensure_type();
            klass.bind_template();
        }
        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }
    impl ObjectImpl for PanelView {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().add_css_class("panel");
            // Translators: the "_" marks the letter that presses the button on the
            // permission-denied page (key A, also with Alt); it is underlined.
            // Keep it different from the letter of "Retry" there.
            self.elevate_key.set(set_mnemonic_label(
                &self.elevate_button,
                &gettext("Open as _administrator"),
            ));
            // Translators: the "_" marks the letter that presses the button on the
            // permission-denied page (key R, also with Alt); it is underlined.
            // Keep it different from the letter of "Open as administrator" there.
            self.retry_key
                .set(set_mnemonic_label(&self.retry_button, &gettext("_Retry")));
            let model = gio::ListStore::new::<EntryObject>();
            let selection = gtk::SingleSelection::new(Some(model.clone()));
            selection.set_autoselect(false);
            selection.set_can_unselect(true);
            let view = column_view::create(&selection, &self.obj());
            let columns = view.columns();
            self.columns
                .set(
                    (0..columns.n_items())
                        .map(|index| columns.item(index).unwrap().downcast().unwrap())
                        .collect(),
                )
                .unwrap();
            let grid = column_view::create_grid(&selection, &self.obj());
            let full_scroll = gtk::ScrolledWindow::new();
            full_scroll.set_child(Some(&view));
            let grid_scroll = gtk::ScrolledWindow::new();
            grid_scroll.set_child(Some(&grid));
            full_scroll.set_hexpand(true);
            full_scroll.set_vexpand(true);
            // The Full list sits between the two side columns of the Miller
            // view; they are hidden in every other view.
            let miller = super::miller::Widgets::new();
            let full_page = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            full_page.append(miller.columns().0);
            full_page.append(&full_scroll);
            full_page.append(miller.columns().1);
            self.list_slot.add_named(&full_page, Some("full"));
            self.list_slot.add_named(&grid_scroll, Some("brief"));
            for scroller in [&full_scroll, &grid_scroll] {
                self.obj().watch_user_scroll(scroller);
            }
            let weak = self.obj().downgrade();
            selection.connect_selection_changed(move |_, _, _| {
                if let Some(panel) = weak.upgrade() {
                    if !panel.imp().rendering.get() {
                        // The user moved the cursor: a scroll position still
                        // waiting for the layout is out of date.
                        panel.imp().restore_top.set(None);
                        panel.set_awaiting_cursor(false);
                        // So is a result the cursor was still to go to.
                        panel.imp().follow_target.replace(None);
                        panel.imp().scrolled_away.set(false);
                        panel.keep_frame_still();
                    }
                    panel.miller_schedule_preview(false);
                }
            });
            self.obj().install_miller(miller);
            self.obj().install_usage_bar();
            self.model.set(model).unwrap();
            self.selection.set(selection).unwrap();
            let weak = self.obj().downgrade();
            let on_layout = move |_: &gtk::Adjustment| {
                if let Some(panel) = weak.upgrade() {
                    panel.try_restore_top();
                }
            };
            let adjustment = view.vadjustment().expect("a column view scrolls");
            adjustment.connect_upper_notify(on_layout.clone());
            adjustment.connect_page_size_notify(on_layout);
            self.view.set(view).unwrap();
            self.grid.set(grid).unwrap();
            self.view_stack.set(self.list_slot.get()).unwrap();
            // Column widths follow the font and text scale, not the listing.
            if let Some(settings) = gtk::Settings::default() {
                for property in ["gtk-font-name", "gtk-xft-dpi"] {
                    let weak = self.obj().downgrade();
                    settings.connect_notify_local(Some(property), move |_, _| {
                        if let Some(panel) = weak.upgrade() {
                            panel.refresh_column_widths();
                        }
                    });
                }
            }
            let weak = self.obj().downgrade();
            self.view.get().unwrap().connect_map(move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.refresh_own_column_widths();
                }
            });
        }
    }
    impl WidgetImpl for PanelView {}
    impl BoxImpl for PanelView {}
}

glib::wrapper! {
    pub struct PanelView(ObjectSubclass<imp::PanelView>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl PanelView {}

/// The folder whose items a listing shows by their relative path: a branch view's
/// root or the real folder of a disk usage view.
fn view_root(location: &Location) -> Option<Location> {
    crate::tools::branch_view::root(location)
        .or_else(|| crate::tools::usage_view::real_root(location))
}

/// How the rows of a listing name their entries when not by the bare name.
pub enum RowPaths {
    /// The path below the root of a branch or disk usage view.
    Under(Location),
    /// Search results: where each item is (`lcmd_core::result_path`).
    Results(Vec<Location>),
}

impl RowPaths {
    pub fn of(&self, entry: &lcmd_core::Entry) -> String {
        match self {
            Self::Under(root) => lcmd_core::relative_path(root, entry),
            Self::Results(roots) => lcmd_core::result_path(roots, entry),
        }
    }
}

fn row_paths(location: &Location) -> Option<RowPaths> {
    view_root(location).map(RowPaths::Under).or_else(|| {
        crate::search::search_form::results_info(location)
            .map(|info| RowPaths::Results(info.form.roots()))
    })
}

/// The name of the folder a local path points at: its last component; for a
/// root `/`, a Windows drive `C:` or a share root the share name (`\\server\share`).
fn folder_name(path: &std::path::Path) -> String {
    use std::path::{Component, Prefix};
    if let Some(name) = path.file_name() {
        return name.to_string_lossy().into_owned();
    }
    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                format!("{}:", char::from(letter).to_ascii_uppercase())
            }
            Prefix::UNC(_, share) | Prefix::VerbatimUNC(_, share) => {
                share.to_string_lossy().into_owned()
            }
            _ => prefix.as_os_str().to_string_lossy().into_owned(),
        },
        _ => "/".to_owned(),
    }
}

fn tab_title(tab: &TabState) -> String {
    let title = location_title_text(&tab.location);
    if title.is_empty() {
        "/".to_owned()
    } else {
        lcmd_core::shown_name(&title).into_owned()
    }
}

/// The label for a location; the root of an archive is labelled with the
/// archive's own name (not `/`).
fn location_title_text(location: &Location) -> String {
    match location {
        Location::Local(path) => folder_name(path),
        Location::Archive { container, inner } => {
            let name = folder_name(&inner.0);
            if name.is_empty() || name == "/" {
                location_title_text(container)
            } else {
                name
            }
        }
        Location::Remote { .. } if lcmd_core::trash::is_trash(location) => {
            lcmd_core::trash::short_name(location).unwrap_or_else(|| gettext("Trash"))
        }
        Location::Remote { uri } if crate::plugins::places::short_name(uri).is_some() => {
            crate::plugins::places::short_name(uri).unwrap_or_default()
        }
        Location::Remote { uri } => {
            let uri = crate::network::ssh_alias::shown(uri);
            uri.trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or(&uri)
                .to_owned()
        }
        Location::Virtual { id } => crate::tools::usage_view::title(location)
            .or_else(|| crate::window::location_title::title(location))
            .unwrap_or_else(|| id.clone()),
    }
}

/// Splits a label with a `_` before the mnemonic letter into Pango markup
/// (the letter underlined, the rest escaped), the plain text and the letter.
/// Without a letter after the `_` the text is plain and has no mnemonic; only
/// the first `_` counts.
fn parse_mnemonic(text: &str) -> (String, String, Option<char>) {
    if let Some((before, rest)) = text.split_once('_')
        && let Some(letter) = rest.chars().next()
    {
        let after = &rest[letter.len_utf8()..];
        return (
            format!(
                "{}<u>{}</u>{}",
                glib::markup_escape_text(before),
                glib::markup_escape_text(&letter.to_string()),
                glib::markup_escape_text(after)
            ),
            format!("{before}{letter}{after}"),
            Some(letter),
        );
    }
    let plain = text.replace('_', "");
    (glib::markup_escape_text(&plain).to_string(), plain, None)
}

/// Sets a button's label from a text with a `_` before the mnemonic letter:
/// the letter is always underlined (GTK underlines only while Alt is held, but
/// the letter works without it), the accessible name has no `_`. Returns the
/// letter.
fn set_mnemonic_label(button: &gtk::Button, text: &str) -> Option<char> {
    let (markup, plain, letter) = parse_mnemonic(text);
    let label = gtk::Label::new(None);
    label.set_markup(&markup);
    button.set_child(Some(&label));
    button.update_property(&[gtk::accessible::Property::Label(&plain)]);
    letter
}

/// Whether the `..` row is shown: the setting is on and `GoParent` has
/// somewhere to go (local, archive at any depth, remote; never virtual).
pub(crate) fn has_parent_row(show_parent: bool, location: &Location) -> bool {
    show_parent && lcmd_core::parent_location(location).is_some()
}
