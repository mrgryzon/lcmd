//! GUI tests of the View modes group in Preferences and of the custom views in
//! the panels. Ignored: each GUI test runs in its own process on an isolated
//! X11 display.

use crate::tests::patience::PATIENCE;
use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side, ViewModeConfig};
use libadwaita as adw;
use libadwaita::prelude::*;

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
        window.set_default_size(1100, 800);
        window.present();
        pump_until("listing", &|| !window.is_loading());
        pump(Duration::from_millis(300));
        window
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
            .find(|row| row.title() == "View mode")
            .expect("chooser");
        let widget = chooser
            .ancestor(adw::PreferencesGroup::static_type())
            .and_downcast::<adw::PreferencesGroup>()
            .expect("group");
        let name = all::<adw::EntryRow>(widget.upcast_ref())
            .into_iter()
            .find(|row| row.title() == "Name")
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
                let check = all::<gtk::CheckButton>(row.upcast_ref())
                    .into_iter()
                    .next()?;
                let buttons = all::<gtk::Button>(row.upcast_ref());
                let button = |tooltip: &str| {
                    buttons
                        .iter()
                        .find(|button| button.tooltip_text().as_deref() == Some(tooltip))
                        .cloned()
                };
                Some((
                    check.label()?.into(),
                    button("Move column up")?,
                    button("Move column down")?,
                ))
            })
            .collect()
    }

    fn titles(&self) -> Vec<String> {
        self.rows().into_iter().map(|row| row.0).collect()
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
            "Git",
            "Comment",
            "Owner",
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
    let harness = Harness::new("viewnarrow", &[("custom-1", "Custom 1")]);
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
                        f64::from(bounds.x() + bounds.width())
                            <= f64::from(group.widget.width()) + 0.5,
                        "a button is cut off"
                    );
                }
            }
            if let Some(directory) = std::env::var_os("LCMD_SHOT_DIR") {
                save_picture(
                    window.upcast_ref(),
                    &group.widget,
                    &PathBuf::from(directory).join(format!("view-modes-{scheme_name}-{width}.png")),
                );
            }
            (group.close)();
            pump(Duration::from_millis(400));
        }
    }
    let _ = std::fs::remove_dir_all(&harness.directory);
}

/// Saves `group` as drawn on the background of its window.
fn save_picture(window: &gtk::Widget, group: &adw::PreferencesGroup, path: &std::path::Path) {
    let (width, height) = (group.width(), group.height());
    let side = |pixels: i32| f32::from(u16::try_from(pixels).unwrap());
    let paintable = gtk::WidgetPaintable::new(Some(group));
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
