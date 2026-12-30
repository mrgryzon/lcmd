//! GUI tests of the View modes group in Preferences and of the custom views in
//! the panels. Ignored: each GUI test runs in its own process on an isolated
//! X11 display.

use crate::tests::patience::PATIENCE;
use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side, ViewModeConfig};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::i18n::gettext;
use crate::window::{LcmdWindow, WindowOptions};

const WIDTH_LABEL: &str = "Width (0 is automatic)";

fn pump(duration: Duration) {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + duration;
    while std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn pump_until(what: &str, predicate: &dyn Fn() -> bool) {
    let deadline = std::time::Instant::now() + PATIENCE;
    while !predicate() && std::time::Instant::now() < deadline {
        pump(Duration::from_millis(20));
    }
    assert!(predicate(), "timed out waiting for {what}");
}

struct Harness {
    app: adw::Application,
    store: Rc<RefCell<Option<ConfigStore>>>,
    directory: PathBuf,
}

impl Harness {
    fn new(name: &str, custom: &[(&str, &str)]) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{name}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(directory.join("config")).unwrap();
        std::fs::create_dir_all(directory.join("files")).unwrap();
        std::fs::write(directory.join("files/a.txt"), "a").unwrap();
        let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let mut modes = store.config().view_modes.clone();
        modes.extend(custom.iter().map(|(id, name)| ViewModeConfig {
            id: (*id).to_owned(),
            name: (*name).to_owned(),
            ..ViewModeConfig::default()
        }));
        store.set("view_modes", &modes).unwrap();
        Self {
            app,
            store: Rc::new(RefCell::new(Some(store))),
            directory,
        }
    }

    /// A window as the application creates it, with both panels showing `view`.
    fn window(&self, view: &str) -> LcmdWindow {
        self.window_of_width(view, 1100)
    }

    fn window_of_width(&self, view: &str, width: i32) -> LcmdWindow {
        let files = Location::local(self.directory.join("files"));
        let mut state = AppState::new(files.clone(), files);
        for panel in &mut state.panels {
            view.clone_into(&mut panel.tabs[0].view_mode);
        }
        let config = self.store.borrow().as_ref().unwrap().config().clone();
        let window = LcmdWindow::new(
            &self.app,
            state,
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config: config.clone(),
                config_store: self.store.clone(),
            },
        );
        window.set_view_modes(config.view_modes);
        window.set_default_size(width, 800);
        window.present();
        pump_until("listing", &|| !window.is_loading());
        pump(Duration::from_millis(300));
        window
    }

    /// Writes the view modes and the custom columns before a window is made.
    fn configure(&self, change: impl FnOnce(&mut Vec<ViewModeConfig>)) {
        let mut modes = self.modes();
        change(&mut modes);
        let mut store = self.store.borrow_mut();
        store.as_mut().unwrap().set("view_modes", &modes).unwrap();
    }

    fn define_custom_column(&self, id: &str, title: &str, template: &str) {
        let column = lcmd_core::CustomColumnConfig {
            id: id.to_owned(),
            title: title.to_owned(),
            template: template.to_owned(),
            ..lcmd_core::CustomColumnConfig::default()
        };
        let mut store = self.store.borrow_mut();
        let store = store.as_mut().unwrap();
        store.set("custom_columns", &[column]).unwrap();
    }

    fn column(&self, id: &str) -> Option<lcmd_core::ColumnConfig> {
        self.modes()[0]
            .columns
            .iter()
            .find(|column| column.id == id)
            .cloned()
    }

    fn modes(&self) -> Vec<ViewModeConfig> {
        self.store
            .borrow()
            .as_ref()
            .unwrap()
            .config()
            .view_modes
            .clone()
    }
}

fn collect(root: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(root.clone());
    let mut child = root.first_child();
    while let Some(next) = child {
        child = next.next_sibling();
        collect(&next, out);
    }
}

fn all<T: IsA<gtk::Widget>>(root: &gtk::Widget) -> Vec<T> {
    let mut widgets = Vec::new();
    collect(root, &mut widgets);
    widgets
        .into_iter()
        .filter_map(|widget| widget.downcast::<T>().ok())
        .collect()
}

/// The widgets of the View modes group in Preferences.
struct Group {
    close: Box<dyn Fn()>,
    widget: adw::PreferencesGroup,
    chooser: adw::ComboRow,
    name: adw::EntryRow,
}

impl Group {
    fn open(window: &LcmdWindow) -> Self {
        let (close, root) = crate::settings::test_open_panels(window);
        pump(Duration::from_millis(600));
        let chooser = all::<adw::ComboRow>(&root)
            .into_iter()
            .find(|row| row.title() == gettext("View mode"))
            .expect("chooser");
        let widget = chooser
            .ancestor(adw::PreferencesGroup::static_type())
            .and_downcast::<adw::PreferencesGroup>()
            .expect("group");
        let name = all::<adw::EntryRow>(widget.upcast_ref())
            .into_iter()
            .find(|row| row.title() == gettext("Name"))
            .expect("name row");
        Self {
            close,
            widget,
            chooser,
            name,
        }
    }

    fn names(&self) -> Vec<String> {
        let model = self
            .chooser
            .model()
            .and_downcast::<gtk::StringList>()
            .unwrap();
        (0..model.n_items())
            .filter_map(|index| model.string(index).map(Into::into))
            .collect()
    }

    fn button(&self, label: &str) -> gtk::Button {
        all::<gtk::Button>(self.widget.upcast_ref())
            .into_iter()
            .find(|button| {
                button.label().as_deref() == Some(label)
                    || button.tooltip_text().as_deref() == Some(label)
            })
            .unwrap_or_else(|| panic!("button {label}"))
    }

    /// The column rows: title and the buttons to move up and down.
    fn rows(&self) -> Vec<(String, gtk::Button, gtk::Button)> {
        all::<gtk::ListBoxRow>(self.widget.upcast_ref())
            .into_iter()
            .filter_map(|row| {
                // An optional column has an unseen check box and a label.
                let check = all::<gtk::CheckButton>(row.upcast_ref())
                    .into_iter()
                    .next()?;
                let title = match check.label().filter(|label| !label.is_empty()) {
                    Some(title) => title,
                    None => check.next_sibling().and_downcast::<gtk::Label>()?.label(),
                };
                let buttons = all::<gtk::Button>(row.upcast_ref());
                let button = |tooltip: &str| {
                    buttons
                        .iter()
                        .find(|button| button.tooltip_text().as_deref() == Some(tooltip))
                        .cloned()
                };
                Some((
                    title.into(),
                    button("Move column up")?,
                    button("Move column down")?,
                ))
            })
            .collect()
    }

    fn titles(&self) -> Vec<String> {
        self.rows().into_iter().map(|row| row.0).collect()
    }

    fn row(&self, id: &str) -> gtk::ListBoxRow {
        all::<gtk::ListBoxRow>(self.widget.upcast_ref())
            .into_iter()
            .find(|row| row.widget_name() == id)
            .unwrap_or_else(|| panic!("no row {id}"))
    }

    /// The button that removes the column `id` from the view.
    fn remove_of(&self, id: &str) -> Option<gtk::Button> {
        all::<gtk::Button>(self.row(id).upcast_ref())
            .into_iter()
            .find(|button| button.widget_name() == "remove-column")
    }

    /// The ids of the columns said to have no room.
    fn without_room(&self) -> Vec<String> {
        all::<gtk::ListBoxRow>(self.widget.upcast_ref())
            .into_iter()
            .filter(|row| {
                all::<gtk::Label>(row.upcast_ref())
                    .iter()
                    .any(|label| label.widget_name() == "no-room" && label.get_visible())
            })
            .map(|row| row.widget_name().into())
            .collect()
    }

    fn spin(&self, id: &str, name: &str) -> gtk::SpinButton {
        all::<gtk::SpinButton>(self.row(id).upcast_ref())
            .into_iter()
            .find(|spin| spin.widget_name() == name)
            .unwrap_or_else(|| panic!("no {name} of {id}"))
    }

    fn add_column(&self) -> gtk::Button {
        self.button(&gettext("Add column…"))
    }
}

/// Label and target of the view items in the Left (`side` = "left") menu.
fn menu_views(window: &LcmdWindow, side: &str) -> Vec<(String, String)> {
    fn walk(model: &gio::MenuModel, action: &str, found: &mut Vec<(String, String)>) {
        for index in 0..model.n_items() {
            let text = |attribute| {
                model
                    .item_attribute_value(index, attribute, None)
                    .and_then(|value| value.str().map(str::to_owned))
            };
            if text("action").as_deref() == Some(action) {
                found.push((text("label").unwrap(), text("target").unwrap()));
            }
            for link in ["submenu", "section"] {
                if let Some(child) = model.item_link(index, link) {
                    walk(&child, action, found);
                }
            }
        }
    }
    let button = all::<gtk::MenuButton>(window.upcast_ref())
        .into_iter()
        .find(|button| button.menu_model().is_some_and(|model| model.n_items() > 4))
        .expect("main menu button");
    let mut found = Vec::new();
    walk(
        &button.menu_model().unwrap(),
        &format!("win.{side}-view"),
        &mut found,
    );
    found
}

fn custom_entries(window: &LcmdWindow, side: &str) -> Vec<(String, String)> {
    let views = menu_views(window, side);
    assert_eq!(
        views[..4].iter().map(|v| v.1.as_str()).collect::<Vec<_>>(),
        ["brief", "full", "thumbnails", "miller"]
    );
    views[4..].to_vec()
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect()
}

fn views(window: &LcmdWindow, side: Side) -> (Vec<String>, Vec<String>) {
    window.with_state(|state| {
        let panel = state.panel(side);
        (
            panel.tabs.iter().map(|tab| tab.view_mode.clone()).collect(),
            panel
                .closed_tabs
                .iter()
                .map(|tab| tab.view_mode.clone())
                .collect(),
        )
    })
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn custom_views_are_renamed_and_removed() {
    let harness = Harness::new("viewmodes", &[]);
    let window = harness.window("full");
    let other = harness.window("full");
    let group = Group::open(&window);
    assert_eq!(group.names(), ["Full"]);
    assert!(!group.name.is_visible(), "a built-in view has no name row");
    for expected in ["Custom 1", "Custom 2"] {
        group.button("Add custom view mode").emit_clicked();
        pump(Duration::from_millis(300));
        assert!(group.name.is_visible());
        assert_eq!(group.name.text(), expected);
    }
    assert_eq!(group.names(), ["Full", "Custom 1", "Custom 2"]);
    group.chooser.set_selected(0);
    assert!(!group.name.is_visible());
    group.chooser.set_selected(1);
    assert_eq!(group.name.text(), "Custom 1");

    // Rename: the id stays, the chooser and every window's menus follow.
    group.name.set_text("  Photo_s ");
    group.name.emit_by_name::<()>("apply", &[]);
    pump(Duration::from_millis(300));
    assert_eq!(group.names(), ["Full", "Photo_s", "Custom 2"]);
    assert_eq!(group.chooser.selected(), 1);
    assert_eq!(harness.modes()[1].id, "custom-1");
    assert_eq!(harness.modes()[1].name, "Photo_s");
    let expected = pairs(&[("Photo__s", "custom-1"), ("Custom 2", "custom-2")]);
    for window in [&window, &other] {
        for side in ["left", "right"] {
            assert_eq!(custom_entries(window, side), expected);
        }
    }
    group.name.set_text("   ");
    group.name.emit_by_name::<()>("apply", &[]);
    pump(Duration::from_millis(300));
    assert!(group.name.has_css_class("error"));
    assert_eq!(
        harness.modes()[1].name,
        "Photo_s",
        "an empty name is refused"
    );

    // Use the view in a shown tab, a background tab, a closed tab and in the
    // other window.
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    window.dispatch(Msg::SetViewMode("custom-1".into()));
    window.dispatch(Msg::OpenTab);
    let closed = window.with_state(|state| state.active_tab().id);
    window.dispatch(Msg::CloseTab {
        side: Side::Left,
        tab_id: closed,
    });
    window.dispatch(Msg::OpenTab);
    window.dispatch(Msg::SetViewMode("full".into()));
    window.dispatch(Msg::SetPanelViewMode {
        side: Side::Right,
        mode: "custom-2".into(),
    });
    other.dispatch(Msg::SetPanelViewMode {
        side: Side::Right,
        mode: "custom-1".into(),
    });
    pump(Duration::from_millis(500));
    assert_eq!(views(&window, Side::Left).0, ["custom-1", "full"]);
    assert_eq!(views(&window, Side::Left).1, ["custom-1"]);

    // Removed at once; the next custom view is shown.
    group.button("Remove view").emit_clicked();
    pump(Duration::from_millis(500));
    assert_eq!(group.names(), ["Full", "Custom 2"]);
    assert_eq!(group.chooser.selected(), 1);
    assert!(group.name.is_visible());
    assert_eq!(
        harness
            .modes()
            .iter()
            .map(|mode| mode.id.as_str())
            .collect::<Vec<_>>(),
        ["full", "custom-2"]
    );
    assert_eq!(views(&window, Side::Left).0, ["full", "full"]);
    assert_eq!(views(&window, Side::Left).1, ["full"]);
    assert_eq!(views(&window, Side::Right).0, ["custom-2"]);
    assert_eq!(views(&other, Side::Right).0, ["full"]);
    assert_eq!(
        other.action_state("right-view").unwrap(),
        "full".to_variant()
    );
    assert_eq!(
        custom_entries(&window, "left"),
        pairs(&[("Custom 2", "custom-2")])
    );

    // Undo puts the view back where it was, and in every tab that lost it,
    // unless the tab's view was changed since.
    window.dispatch(Msg::SetPanelViewMode {
        side: Side::Right,
        mode: "brief".into(),
    });
    assert!(window.undo_removal());
    pump(Duration::from_millis(500));
    assert_eq!(group.names(), ["Full", "Photo_s", "Custom 2"]);
    assert_eq!(group.chooser.selected(), 1);
    assert_eq!(views(&window, Side::Left).0, ["custom-1", "full"]);
    assert_eq!(views(&window, Side::Left).1, ["custom-1"]);
    assert_eq!(views(&window, Side::Right).0, ["brief"]);
    assert_eq!(views(&other, Side::Right).0, ["custom-1"]);
    group.button("Remove view").emit_clicked();
    pump(Duration::from_millis(500));
    window.dispatch(Msg::SetPanelViewMode {
        side: Side::Right,
        mode: "custom-2".into(),
    });

    // The last custom view gone, the menu keeps its "Custom view" item.
    group.chooser.set_selected(1);
    group.button("Remove view").emit_clicked();
    pump(Duration::from_millis(500));
    assert_eq!(group.chooser.selected(), 0);
    assert!(!group.name.is_visible());
    assert_eq!(views(&window, Side::Right).0, ["full"]);
    assert_eq!(
        custom_entries(&window, "right"),
        pairs(&[("Custom view", "custom")])
    );
    (group.close)();

    // A saved tab that shows a view which is gone opens in Full.
    let restored = harness.window("custom-1");
    for side in [Side::Left, Side::Right] {
        assert_eq!(views(&restored, side).0, ["full"]);
    }
    let _ = std::fs::remove_dir_all(&harness.directory);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn column_rows_have_titles_and_move_with_buttons_and_keys() {
    let harness = Harness::new("viewcolumns", &[]);
    harness.configure(|modes| {
        for column in lcmd_core::optional_columns::OPTIONAL_COLUMNS {
            lcmd_core::set_view_column(&mut modes[0], column.id, true);
        }
    });
    let window = harness.window("full");
    let group = Group::open(&window);
    assert_eq!(
        group.titles(),
        [
            "Name",
            "Ext",
            "Size",
            "Date",
            "Attr",
            "Owner",
            "Comment",
            "Git",
            "Sender",
            "Subject",
            "Message date"
        ]
    );
    let labels = all::<gtk::Label>(group.widget.upcast_ref())
        .into_iter()
        .filter(|label| label.text() == WIDTH_LABEL)
        .count();
    assert_eq!(labels, 11, "every row says that 0 is automatic");
    let rows = group.rows();
    assert!(!rows[0].1.is_sensitive() && rows[0].2.is_sensitive());
    assert!(rows[10].1.is_sensitive() && !rows[10].2.is_sensitive());

    let down = rows[0].2.clone();
    down.grab_focus();
    let order = || -> Vec<String> {
        harness.modes()[0]
            .columns
            .iter()
            .map(|column| column.id.clone())
            .collect()
    };
    let press_space = || {
        let status = crate::tests::test_input::command("send_keys")
            .args(["space"])
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        pump(Duration::from_millis(500));
    };
    press_space();
    assert_eq!(order()[..3], ["ext", "name", "size"]);
    assert!(down.has_focus(), "the focus stays on the button");
    press_space();
    assert_eq!(order()[..3], ["ext", "size", "name"]);
    assert_eq!(group.titles()[..3], ["Ext", "Size", "Name"]);
    let rows = group.rows();
    assert!(!rows[0].1.is_sensitive() && rows[2].1.is_sensitive());

    // Up from the second place reaches the top: the focus goes to "down".
    let up = group.rows()[1].1.clone();
    up.grab_focus();
    press_space();
    assert_eq!(order()[..3], ["size", "ext", "name"]);
    assert!(!up.is_sensitive());
    assert!(group.rows()[0].2.has_focus());
    (group.close)();
    let _ = std::fs::remove_dir_all(&harness.directory);
}

/// Presses keys on the real keyboard of the test display.
fn keys(names: &[&str]) {
    for name in names {
        let status = crate::tests::test_input::command("send_keys")
            .args([name])
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        pump(Duration::from_millis(150));
    }
    pump(Duration::from_millis(400));
}

/// The headers of the shown columns of a panel.
fn headers(window: &LcmdWindow, side: Side) -> Vec<String> {
    let columns = window.panel(side).view().columns();
    (0..columns.n_items())
        .filter_map(|index| columns.item(index).and_downcast::<gtk::ColumnViewColumn>())
        .filter(gtk::ColumnViewColumn::is_visible)
        .filter_map(|column| column.title().map(Into::into))
        .collect()
}

fn focused(window: &LcmdWindow) -> Option<gtk::Widget> {
    gtk::prelude::GtkWindowExt::focus(window)
}

fn has_focus_within(window: &LcmdWindow, widget: &impl IsA<gtk::Widget>) -> bool {
    focused(window).is_some_and(|focus| focus == *widget.upcast_ref() || focus.is_ancestor(widget))
}

/// The dialog of "Add column…".
struct Chooser {
    dialog: adw::Dialog,
    search: gtk::SearchEntry,
}

impl Chooser {
    fn current(window: &LcmdWindow) -> Self {
        let search = || {
            let dialog = window.visible_dialog()?;
            let search = all::<gtk::SearchEntry>(dialog.upcast_ref())
                .into_iter()
                .find(|entry| entry.widget_name() == "column-chooser-search")?;
            Some((dialog, search))
        };
        pump_until("the dialog", &|| search().is_some());
        pump(Duration::from_millis(500));
        let (dialog, search) = search().unwrap();
        Self { dialog, search }
    }

    fn rows(&self) -> Vec<adw::ActionRow> {
        all::<adw::ActionRow>(self.dialog.upcast_ref())
            .into_iter()
            .filter(gtk::prelude::WidgetExt::get_visible)
            .collect()
    }

    fn ids(&self) -> Vec<String> {
        self.rows()
            .iter()
            .map(|row| row.widget_name().into())
            .collect()
    }

    fn headings(&self) -> Vec<String> {
        all::<adw::PreferencesGroup>(self.dialog.upcast_ref())
            .into_iter()
            .filter(gtk::prelude::WidgetExt::get_visible)
            .map(|group| group.title().into())
            .collect()
    }

    fn status(&self) -> Option<String> {
        all::<adw::StatusPage>(self.dialog.upcast_ref())
            .into_iter()
            .find(gtk::prelude::WidgetExt::get_visible)
            .map(|status| status.title().into())
    }

    fn closed(window: &LcmdWindow) {
        pump_until("the dialog closes", &|| {
            window.visible_dialog().is_none_or(|dialog| {
                !all::<gtk::SearchEntry>(dialog.upcast_ref())
                    .iter()
                    .any(|entry| entry.widget_name() == "column-chooser-search")
            })
        });
        pump(Duration::from_millis(400));
    }
}

const USUAL: [&str; 5] = ["Name", "Ext", "Size", "Date", "Attr"];

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn columns_are_added_with_the_keyboard_and_removed() {
    let harness = Harness::new("viewadd", &[]);
    harness.define_custom_column("kib", "Kibibytes", "{size / 1024}");
    // One panel each, wide enough to show every column: the left one here,
    // the right one in the other window. That one is smaller, as the keys go to
    // the largest.
    let window = harness.window_of_width("full", 1900);
    let other = harness.window_of_width("full", 1880);
    for (window, action) in [(&window, "show-only-left"), (&other, "show-only-right")] {
        gio::prelude::ActionGroupExt::activate_action(window, action, None);
    }
    pump(Duration::from_millis(600));
    let group = Group::open(&window);
    assert_eq!(group.titles(), USUAL);
    assert!(group.remove_of("size").is_none(), "a usual column stays");

    let add = group.add_column();
    add.grab_focus();
    keys(&["space"]);
    let chooser = Chooser::current(&window);
    assert!(has_focus_within(&window, &chooser.search), "search first");
    assert_eq!(
        chooser.headings(),
        ["Files", "Git", "E-mail messages", "Custom columns"]
    );
    assert_eq!(
        chooser.ids(),
        [
            "owner",
            "comment",
            "git",
            "custom:mail:sender",
            "custom:mail:subject",
            "custom:mail:date",
            "custom:kib"
        ]
    );
    for row in chooser.rows() {
        assert!(!row.subtitle().unwrap_or_default().is_empty());
    }
    // By group, and by description.
    chooser.search.set_text("e-mail");
    pump(Duration::from_millis(500));
    assert_eq!(chooser.headings(), ["E-mail messages"]);
    chooser.search.set_text("nothing like it");
    pump(Duration::from_millis(500));
    assert_eq!(chooser.ids(), [] as [String; 0]);
    assert_eq!(chooser.status().as_deref(), Some("No matching columns"));
    chooser.search.set_text("");
    pump(Duration::from_millis(500));

    // Typed and confirmed with Enter.
    keys(&["c", "o", "m", "m", "e"]);
    assert_eq!(chooser.ids(), ["comment"]);
    keys(&["Return"]);
    assert!(harness.column("comment").is_some_and(|c| c.visible));
    assert!(chooser.ids().is_empty(), "it is not offered any more");
    // Escape clears the search, then closes.
    keys(&["Escape"]);
    assert_eq!(chooser.search.text(), "");
    assert!(!chooser.ids().contains(&"comment".to_owned()));
    // Down to the first row, and space to add it: the focus goes on.
    keys(&["Down", "space"]);
    assert!(harness.column("owner").is_some_and(|c| c.visible));
    assert_eq!(chooser.ids()[0], "git");
    assert!(has_focus_within(&window, &chooser.rows()[0]));
    keys(&["Escape"]);
    Chooser::closed(&window);
    assert!(add.has_focus(), "back on the button");
    assert_eq!(group.titles()[5..], ["Comment", "Owner"]);
    for (window, side) in [(&window, Side::Left), (&other, Side::Right)] {
        let shown = headers(window, side);
        assert!(shown.contains(&"Comment".to_owned()), "{shown:?}");
        assert!(shown.contains(&"Owner".to_owned()), "{shown:?}");
    }

    // A custom column is offered by its title.
    add.emit_clicked();
    let chooser = Chooser::current(&window);
    keys(&["k", "i", "b", "i"]);
    assert_eq!(chooser.ids(), ["custom:kib"]);
    keys(&["Return", "Escape", "Escape"]);
    Chooser::closed(&window);
    assert_eq!(group.titles()[5..], ["Comment", "Owner", "Kibibytes"]);
    assert!(headers(&window, Side::Left).contains(&"Kibibytes".to_owned()));

    // Removed: the focus goes to the next Remove button, then to "Add column…".
    let remove = group.remove_of("comment").expect("remove button");
    remove.grab_focus();
    keys(&["space"]);
    assert_eq!(group.titles()[5..], ["Owner", "Kibibytes"]);
    assert_eq!(harness.column("comment").map(|c| c.visible), Some(false));
    assert!(group.remove_of("owner").unwrap().has_focus());
    assert!(!headers(&window, Side::Left).contains(&"Comment".to_owned()));
    assert!(!headers(&other, Side::Right).contains(&"Comment".to_owned()));
    let remove = group.remove_of("custom:kib").expect("remove button");
    remove.grab_focus();
    keys(&["space"]);
    assert!(add.has_focus());
    assert!(!headers(&window, Side::Left).contains(&"Kibibytes".to_owned()));
    // The column editor and the views agree.
    assert!(!lcmd_core::view_shows_column(
        &harness.modes()[0],
        "custom:kib"
    ));

    // With everything added the dialog says so.
    add.emit_clicked();
    let chooser = Chooser::current(&window);
    while let Some(row) = chooser.rows().first() {
        row.emit_by_name::<()>("activated", &[]);
        pump(Duration::from_millis(200));
    }
    assert_eq!(chooser.status().as_deref(), Some("Nothing to add"));
    chooser.dialog.close();
    Chooser::closed(&window);
    (group.close)();
    let _ = std::fs::remove_dir_all(&harness.directory);
}

/// A configuration that lists hidden columns, as older versions wrote it.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn hidden_optional_columns_are_not_listed_and_moves_step_over_them() {
    let harness = Harness::new("viewold", &[]);
    harness.configure(|modes| {
        let column = |id: &str, visible, width| lcmd_core::ColumnConfig {
            id: id.to_owned(),
            visible,
            width,
            ..lcmd_core::ColumnConfig::default()
        };
        modes[0].columns = vec![
            column("name", true, 0),
            column("git", false, 0),
            column("owner", true, 130),
            column("comment", false, 222),
            column("size", true, 0),
        ];
    });
    let window = harness.window("full");
    let group = Group::open(&window);
    assert_eq!(group.titles(), ["Name", "Owner", "Size"]);
    let order = || -> Vec<String> {
        harness.modes()[0]
            .columns
            .iter()
            .filter(|column| column.visible)
            .map(|column| column.id.clone())
            .collect()
    };
    // One press moves one place in the list, past what is not listed.
    group.rows()[1].1.grab_focus();
    keys(&["space"]);
    assert_eq!(order(), ["owner", "name", "size"]);
    assert_eq!(group.titles(), ["Owner", "Name", "Size"]);
    group.rows()[1].2.grab_focus();
    keys(&["space"]);
    assert_eq!(order(), ["owner", "size", "name"]);
    assert_eq!(group.titles(), ["Owner", "Size", "Name"]);
    assert_eq!(harness.modes()[0].columns.len(), 5, "nothing is lost");

    // Added again it goes to the end, with the width it had.
    group.add_column().emit_clicked();
    let chooser = Chooser::current(&window);
    assert!(!chooser.ids().contains(&"owner".to_owned()));
    let row = chooser
        .rows()
        .into_iter()
        .find(|row| row.widget_name() == "comment")
        .expect("offered");
    row.emit_by_name::<()>("activated", &[]);
    pump(Duration::from_millis(500));
    chooser.dialog.close();
    Chooser::closed(&window);
    assert_eq!(order(), ["owner", "size", "name", "comment"]);
    let added = harness.modes()[0].columns.last().cloned().unwrap();
    assert_eq!((added.id.as_str(), added.width), ("comment", 222));

    // A new custom view does not take the hidden columns over.
    group.button("Add custom view mode").emit_clicked();
    pump(Duration::from_millis(500));
    assert!(harness.modes()[1].columns.iter().all(|c| c.id != "git"));
    (group.close)();
    let _ = std::fs::remove_dir_all(&harness.directory);
}

/// A column the view shows but no panel has room for says so in its row, and
/// no longer once there is room.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_column_without_room_says_so() {
    let harness = Harness::new("viewroom", &[]);
    harness.configure(|modes| {
        lcmd_core::set_view_column(&mut modes[0], "owner", true);
    });
    // Preferences as a dialog: the panels behind it are laid out as before.
    harness
        .store
        .borrow_mut()
        .as_mut()
        .unwrap()
        .set("tool_windows.preferences", "separate_window")
        .unwrap();
    let window = harness.window_of_width("full", 1900);
    gio::prelude::ActionGroupExt::activate_action(&window, "show-only-left", None);
    pump(Duration::from_millis(600));
    let group = Group::open(&window);
    assert_eq!(group.without_room(), [] as [String; 0]);

    // Added where it fits, then given a width that leaves no room.
    group.add_column().emit_clicked();
    let chooser = Chooser::current(&window);
    let comment = chooser
        .rows()
        .into_iter()
        .find(|row| row.widget_name() == "comment")
        .expect("offered");
    comment.emit_by_name::<()>("activated", &[]);
    chooser.dialog.close();
    Chooser::closed(&window);
    assert_eq!(group.without_room(), [] as [String; 0]);
    group.spin("owner", "hide-below").set_value(5000.0);
    pump_until("the note", &|| group.without_room() == ["owner"]);
    if let Some(directory) = std::env::var_os("LCMD_SHOT_DIR") {
        // Drawn once more, with the note.
        pump(Duration::from_millis(800));
        save_picture(
            window.upcast_ref(),
            group.widget.upcast_ref(),
            &PathBuf::from(directory).join("view-modes-no-room.png"),
        );
    }
    group.spin("owner", "hide-below").set_value(0.0);
    pump_until("no note", &|| group.without_room().is_empty());

    // The window gets narrow while Preferences is open, and wide again.
    crate::tests::test_input::resize_shown_window(&window, 500, 800);
    pump_until("notes in a narrow window", &|| {
        group.without_room().contains(&"comment".to_owned())
    });
    assert!(!group.without_room().contains(&"name".to_owned()));
    // A column that is switched off has nothing to say.
    let attrs = all::<gtk::CheckButton>(group.row("attrs").upcast_ref())
        .into_iter()
        .next()
        .unwrap();
    attrs.set_active(false);
    pump(Duration::from_millis(500));
    assert!(!group.without_room().contains(&"attrs".to_owned()));
    // On again: with the narrower fonts of some platforms the rest would fit.
    attrs.set_active(true);
    crate::tests::test_input::resize_shown_window(&window, 1900, 800);
    pump_until("room again", &|| group.without_room().is_empty());

    // Added to a narrow panel, the column says so at once.
    group.remove_of("comment").unwrap().emit_clicked();
    crate::tests::test_input::resize_shown_window(&window, 500, 800);
    pump(Duration::from_millis(800));
    group.add_column().emit_clicked();
    let chooser = Chooser::current(&window);
    let comment = chooser
        .rows()
        .into_iter()
        .find(|row| row.widget_name() == "comment")
        .expect("offered");
    comment.emit_by_name::<()>("activated", &[]);
    chooser.dialog.close();
    Chooser::closed(&window);
    pump_until("the new column's note", &|| {
        group.without_room().contains(&"comment".to_owned())
    });
    // A view no panel shows says nothing.
    group.button("Add custom view mode").emit_clicked();
    pump(Duration::from_millis(500));
    assert_eq!(group.without_room(), [] as [String; 0]);
    (group.close)();
    let _ = std::fs::remove_dir_all(&harness.directory);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn every_custom_view_is_reached_by_menu_and_shortcut() {
    let harness = Harness::new("viewmenu", &[("one", "Photos"), ("two", "Sizes")]);
    let window = harness.window("full");
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    window.focus_active_panel();
    assert_eq!(
        custom_entries(&window, "left"),
        pairs(&[("Photos", "one"), ("Sizes", "two")])
    );
    let shown = || window.tab_settings(Side::Left).1;
    for expected in ["one", "two", "one"] {
        let status = crate::tests::test_input::command("send_keys")
            .args(["Control_L+Shift_L+F1"])
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        pump_until(expected, &|| shown() == expected);
        assert_eq!(
            window.action_state("left-view").unwrap(),
            expected.to_variant(),
            "the menu marks the view shown"
        );
    }
    gio::prelude::ActionGroupExt::activate_action(&window, "left-view", Some(&"two".to_variant()));
    assert_eq!(shown(), "two");
    assert_eq!(window.tab_settings(Side::Right).1, "full");
    let _ = std::fs::remove_dir_all(&harness.directory);
}

/// The group fits a phone-sized window. With `LCMD_SHOT_DIR` it saves pictures
/// of it, light and dark, wide and 360 pixels.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_view_modes_group_fits_a_narrow_window() {
    check_narrow("viewnarrow", "en");
}

/// The same with the longer words of German. gettext takes the language from
/// the environment: the check runs in a child process.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[cfg(unix)]
fn the_view_modes_group_fits_a_narrow_window_in_german() {
    const CHILD: &str = "LCMD_TEST_VIEW_LANGUAGE";
    let module = module_path!().split_once("::").expect("crate name").1;
    let name = format!("{module}::the_view_modes_group_fits_a_narrow_window_in_german");
    if std::env::var_os(CHILD).is_some() {
        let dir = crate::i18n::locale_dir().expect("catalogs");
        assert_eq!(crate::i18n::init_with(Some(&dir), "de"), None);
        check_narrow("viewnarrowde", "de");
        assert_ne!(gettext("Cancel"), "Cancel");
        return;
    }
    // gettext ignores LANGUAGE in the C locale: any real one will do.
    let installed = std::process::Command::new("locale")
        .arg("-a")
        .output()
        .expect("locale -a");
    let installed = String::from_utf8_lossy(&installed.stdout);
    let locale = installed
        .lines()
        .find(|locale| {
            !["C", "POSIX"].contains(&locale.split('.').next().unwrap_or_default())
                && locale.to_lowercase().ends_with("utf8")
        })
        .expect("a UTF-8 locale");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([&name, "--exact", "--ignored", "--test-threads=1"])
        .env(CHILD, "1")
        .env("LANGUAGE", "de")
        .env("LC_ALL", locale)
        .env("LCMD_LANGUAGE_APPLIED", "1")
        .status()
        .unwrap();
    assert!(status.success());
}

fn check_narrow(name: &str, language: &str) {
    let harness = Harness::new(name, &[("custom-1", "Custom 1")]);
    harness.define_custom_column("kib", "Kibibytes", "{size / 1024}");
    harness.configure(|modes| {
        for id in ["git", "custom:mail:date", "custom:kib"] {
            lcmd_core::set_view_column(&mut modes[1], id, true);
        }
    });
    let window = harness.window("full");
    for (scheme, scheme_name) in [
        (adw::ColorScheme::ForceLight, "light"),
        (adw::ColorScheme::ForceDark, "dark"),
    ] {
        // Xvfb without a window manager takes 10 px of a window for its borders.
        for width in [1100, 370] {
            adw::StyleManager::default().set_color_scheme(scheme);
            window.set_default_size(width, 900);
            pump(Duration::from_millis(600));
            let group = Group::open(&window);
            group.chooser.set_selected(1);
            pump(Duration::from_millis(600));
            // A narrow window shows the list of sections first.
            if !group.widget.is_mapped() {
                for split in all::<adw::NavigationSplitView>(window.upcast_ref()) {
                    split.set_show_content(true);
                }
                pump(Duration::from_millis(600));
            }
            pump_until("the group", &|| group.widget.width() > 0);
            // The group itself needs no more than the window has. In other
            // languages other sections of the page may be wider.
            let needed = group.widget.measure(gtk::Orientation::Horizontal, -1).0;
            assert!(needed + 24 <= width, "{needed} in {width}");
            if language == "en" {
                check_inside(&window, &group, width);
                check_aligned(&group);
            }
            let shot = |what: &str, widget: &gtk::Widget| {
                if let Some(directory) = std::env::var_os("LCMD_SHOT_DIR") {
                    let file = format!("{what}-{language}-{scheme_name}-{width}.png");
                    save_picture(
                        window.upcast_ref(),
                        widget,
                        &PathBuf::from(directory).join(file),
                    );
                }
            };
            shot("view-modes", group.widget.upcast_ref());
            group.add_column().emit_clicked();
            let chooser = Chooser::current(&window);
            assert!(chooser.dialog.width() <= window.width());
            for row in chooser.rows() {
                let bounds = row.compute_bounds(&chooser.dialog).unwrap();
                assert!(
                    f64::from(bounds.x() + bounds.width())
                        <= f64::from(chooser.dialog.width()) + 0.5,
                    "a row is cut off"
                );
            }
            shot("add-column", chooser.dialog.upcast_ref());
            chooser.dialog.close();
            Chooser::closed(&window);
            (group.close)();
            pump(Duration::from_millis(400));
        }
    }
    let _ = std::fs::remove_dir_all(&harness.directory);
}

/// Nothing of the group reaches past the window.
fn check_inside(window: &LcmdWindow, group: &Group, width: i32) {
    assert!(
        group.widget.width() <= window.width(),
        "{} in {}",
        group.widget.width(),
        window.width()
    );
    assert!(window.width() <= width, "{}", window.width());
    for row in all::<gtk::ListBoxRow>(group.widget.upcast_ref()) {
        for button in all::<gtk::Button>(row.upcast_ref()) {
            if !button.is_mapped() {
                continue;
            }
            let bounds = button.compute_bounds(&group.widget).unwrap();
            assert!(
                f64::from(bounds.x() + bounds.width()) <= f64::from(group.widget.width()) + 0.5,
                "a button is cut off"
            );
        }
    }
}

/// The Remove buttons stand at the right edge of their rows, and the width
/// fields of all rows line up.
fn check_aligned(group: &Group) {
    let mut removes = 0;
    let mut widths: Vec<f32> = Vec::new();
    for row in all::<gtk::ListBoxRow>(group.widget.upcast_ref()) {
        for button in all::<gtk::Button>(row.upcast_ref()) {
            if button.widget_name() != "remove-column" {
                continue;
            }
            let bounds = button.compute_bounds(&row).unwrap();
            #[allow(clippy::cast_precision_loss)]
            let edge = row.width() as f32 - 12.0;
            assert!(
                (bounds.x() + bounds.width() - edge).abs() <= 1.0,
                "Remove of {} ends at {}, not at {edge}",
                row.widget_name(),
                bounds.x() + bounds.width()
            );
            removes += 1;
        }
        // The first field of a row is the width.
        if let Some(spin) = all::<gtk::SpinButton>(row.upcast_ref()).first() {
            widths.push(spin.compute_bounds(&group.widget).unwrap().x());
        }
    }
    assert_eq!(removes, 3, "one for each added column");
    assert!(
        widths
            .windows(2)
            .all(|pair| (pair[0] - pair[1]).abs() <= 1.0),
        "width fields at {widths:?}"
    );
}

/// Saves `widget` as drawn on the background of its window.
fn save_picture(window: &gtk::Widget, widget: &gtk::Widget, path: &std::path::Path) {
    let (width, height) = (widget.width(), widget.height());
    let side = |pixels: i32| f32::from(u16::try_from(pixels).unwrap());
    let paintable = gtk::WidgetPaintable::new(Some(widget));
    let snapshot = gtk::Snapshot::new();
    let background = if adw::StyleManager::default().is_dark() {
        gtk::gdk::RGBA::new(0.13, 0.13, 0.15, 1.0)
    } else {
        gtk::gdk::RGBA::new(0.98, 0.98, 0.98, 1.0)
    };
    let bounds = gtk::graphene::Rect::new(0.0, 0.0, side(width), side(height));
    snapshot.append_color(&background, &bounds);
    paintable.snapshot(&snapshot, f64::from(width), f64::from(height));
    window
        .native()
        .and_then(|native| native.renderer())
        .expect("renderer")
        .render_texture(snapshot.to_node().expect("drawn"), Some(&bounds))
        .save_to_png(path)
        .unwrap();
}

/// The picture under the pointer while a column row is dragged is the column's
/// title; without one GTK shows the dragged value, the column's id.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_dragged_column_row_shows_the_title_of_the_column() {
    let harness = Harness::new("columndrag", &[]);
    harness.configure(|modes| {
        lcmd_core::set_view_column(&mut modes[0], "custom:mail:sender", true);
    });
    let window = harness.window("full");
    let group = Group::open(&window);
    let row = group.row("custom:mail:sender");
    row.grab_focus();
    pump(Duration::from_millis(500));

    let shown = Rc::new(RefCell::new(None));
    let controllers = row.observe_controllers();
    let source = (0..controllers.n_items())
        .find_map(|index| controllers.item(index).and_downcast::<gtk::DragSource>())
        .expect("the row's drag source");
    let seen = shown.clone();
    // Runs after the row's own handler, which was connected first.
    source.connect_drag_begin(move |_, drag| {
        let child = gtk::DragIcon::for_drag(drag)
            .downcast::<gtk::DragIcon>()
            .ok()
            .and_then(|icon| icon.child());
        seen.replace(Some(
            child
                .and_downcast::<gtk::Label>()
                .map(|label| label.text().to_string()),
        ));
    });

    // Beside the title, where the row has nothing that takes the press.
    let bounds = row.compute_bounds(&window).expect("the row is shown");
    let (dx, dy) = crate::tests::test_input::surface_offset(&window);
    let x = f64::from(bounds.x()) + 4.0 + dx;
    let y = f64::from(bounds.y() + bounds.height() / 2.0) + dy;
    for (x, mode) in [(x, "press"), (x + 30.0, "move"), (x + 60.0, "move")] {
        let status = crate::tests::test_input::command("send_click")
            .arg(x.round().to_string())
            .arg(y.round().to_string())
            .arg(mode)
            .status()
            .expect("python3");
        assert!(status.success(), "{mode} failed");
        pump(Duration::from_millis(250));
    }
    pump_until("the drag to begin", &|| shown.borrow().is_some());
    let status = crate::tests::test_input::command("send_click")
        .arg((x + 60.0).round().to_string())
        .arg(y.round().to_string())
        .arg("release")
        .status()
        .expect("python3");
    assert!(status.success(), "release failed");
    pump(Duration::from_millis(300));
    assert_eq!(*shown.borrow(), Some(Some(gettext("Sender"))));
    (group.close)();
    let _ = std::fs::remove_dir_all(&harness.directory);
}
