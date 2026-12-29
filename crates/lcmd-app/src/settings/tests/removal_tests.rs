//! GUI tests of removing entries of the settings: at once, with a toast that
//! offers Undo. Ignored: each GUI test runs in its own process on an isolated
//! X11 display.
//!
//! With `LCMD_SHOT_DIR` set, pictures of the toasts are saved there, in the
//! light and the dark style and at 360 pixels.

use crate::tests::patience::PATIENCE;
use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use gtk::prelude::*;
use lcmd_core::{
    AppState, BookmarkConfig, ColorRuleConfig, Config, ConfigStore, LaunchRule, Location, Side,
    UserCommandConfig, network::NetworkLocation,
};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::places::gui_tests::places_tests::screenshot;
use crate::window::{LcmdWindow, WindowOptions};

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

fn wait(what: &str, predicate: &dyn Fn() -> bool) {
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

fn bookmark(location: &str, label: &str) -> BookmarkConfig {
    BookmarkConfig {
        location: location.to_owned(),
        label: label.to_owned(),
    }
}

impl Harness {
    /// Two of every kind of entry that has no default.
    fn new(name: &str) -> Self {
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
        std::fs::create_dir_all(directory.join("files")).unwrap();
        std::fs::write(directory.join("files/a.txt"), "a").unwrap();
        let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        store
            .set(
                "places.bookmarks",
                vec![bookmark("/tmp", "Temp"), bookmark("/usr", "Programs")],
            )
            .unwrap();
        let rules: Vec<_> = ["*.iso", "*.log"]
            .map(|mask| ColorRuleConfig {
                mask: mask.to_owned(),
                css_class: "accent".to_owned(),
            })
            .to_vec();
        store.set("color_rules", &rules).unwrap();
        let launch: Vec<_> = ["*.sh", "*.py"]
            .map(|mask| LaunchRule {
                mask: mask.to_owned(),
                ..LaunchRule::default()
            })
            .to_vec();
        store.set("programs.rules", &launch).unwrap();
        let commands: Vec<_> = ["one", "two"]
            .map(|id| UserCommandConfig {
                id: id.to_owned(),
                title: format!("Command {id}"),
                program: "true".to_owned(),
                ..UserCommandConfig::default()
            })
            .to_vec();
        store.set("user_commands", &commands).unwrap();
        let locations: Vec<_> = ["alpha", "beta"]
            .map(|name| NetworkLocation {
                id: format!("{name:0<32}"),
                name: name.to_owned(),
                uri: format!("sftp://{name}.invalid/"),
                trusted_certificate: Some("AA".to_owned()),
                ..NetworkLocation::default()
            })
            .to_vec();
        store.set("network.locations", &locations).unwrap();
        store.save().unwrap();
        Self {
            app,
            store: Rc::new(RefCell::new(Some(store))),
            directory,
        }
    }

    fn window(&self, width: i32) -> LcmdWindow {
        let files = Location::local(self.directory.join("files"));
        let state = AppState::new(files.clone(), files);
        let config = self.config();
        let window = LcmdWindow::new(
            &self.app,
            state,
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: self.store.clone(),
            },
        );
        crate::commands::user_commands::sync(&self.config());
        window.set_default_size(width, 800);
        window.present();
        wait("listing", &|| !window.is_loading());
        pump(Duration::from_millis(300));
        window
    }

    fn config(&self) -> Config {
        self.store.borrow().as_ref().unwrap().config().clone()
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

fn named(root: &gtk::Widget, name: &str) -> Vec<gtk::Button> {
    all::<gtk::Button>(root)
        .into_iter()
        .filter(|button| button.widget_name() == name)
        .collect()
}

fn title(window: &LcmdWindow) -> String {
    window.removal_title().unwrap_or_default()
}

fn focused(window: &LcmdWindow) -> Option<gtk::Widget> {
    gtk::prelude::GtkWindowExt::focus(window)
}

/// Removes the first entry with the button `name`, checks the toast and the
/// focus, undoes and compares what `part` reads of the configuration.
fn remove_and_undo<T: PartialEq + std::fmt::Debug>(
    harness: &Harness,
    window: &LcmdWindow,
    page: &gtk::Widget,
    name: &str,
    said: &str,
    part: impl Fn(&Config) -> T,
) {
    let before = part(&harness.config());
    wait(name, &|| !named(page, name).is_empty());
    let button = named(page, name)[0].clone();
    button.grab_focus();
    button.emit_clicked();
    pump(Duration::from_millis(400));
    assert_ne!(part(&harness.config()), before, "{name}: not removed");
    assert_eq!(title(window), said);
    assert_eq!(window.removal_toast().unwrap().timeout(), 10);
    // The focus is on the Remove button of the entry that took its place.
    assert_eq!(
        focused(window).map(|widget| widget.widget_name().to_string()),
        Some(name.to_owned()),
        "{name}: focus"
    );
    assert!(window.undo_removal());
    pump(Duration::from_millis(400));
    assert_eq!(part(&harness.config()), before, "{name}: not restored");
    assert_eq!(window.removal_toast(), None);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn every_editor_of_preferences_offers_undo() {
    let harness = Harness::new("rmeditors");
    let window = harness.window(1100);
    let (close, page) = crate::settings::test_open_page(&window, "general");
    pump(Duration::from_millis(500));

    remove_and_undo(
        &harness,
        &window,
        &page,
        "bookmark-remove",
        "Bookmark “Temp” removed",
        |config| config.places.bookmarks.clone(),
    );
    remove_and_undo(
        &harness,
        &window,
        &page,
        "color-rule-remove",
        "Color rule “*.iso” removed",
        |config| config.color_rules.clone(),
    );
    remove_and_undo(
        &harness,
        &window,
        &page,
        "launch-rule-remove",
        "Launch rule “*.sh” removed",
        |config| config.programs.rules.clone(),
    );
    let first = harness.config().patterns.saved[0].name.clone();
    remove_and_undo(
        &harness,
        &window,
        &page,
        "saved-pattern-remove",
        &format!("Saved pattern “{first}” removed"),
        |config| config.patterns.saved.clone(),
    );
    remove_and_undo(
        &harness,
        &window,
        &page,
        "user-command-remove",
        "Command “Command one” removed",
        |config| config.user_commands.clone(),
    );

    // The toolbar: the button goes back to its place.
    let toolbar = harness.config().toolbar;
    named(&page, "toolbar-remove")[2].emit_clicked();
    pump(Duration::from_millis(400));
    assert_eq!(harness.config().toolbar.len(), toolbar.len() - 1);
    assert!(title(&window).ends_with("removed from the toolbar"));
    assert!(window.undo_removal());
    pump(Duration::from_millis(400));
    assert_eq!(harness.config().toolbar, toolbar);
    close();
    let _ = std::fs::remove_dir_all(&harness.directory);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn several_removals_and_changes_made_in_between() {
    let harness = Harness::new("rmseveral");
    let window = harness.window(1100);
    let (close, page) = crate::settings::test_open_page(&window, "general");
    pump(Duration::from_millis(500));
    named(&page, "bookmark-remove")[0].emit_clicked();
    pump(Duration::from_millis(300));
    named(&page, "color-rule-remove")[1].emit_clicked();
    pump(Duration::from_millis(300));
    assert_eq!(title(&window), "Color rule “*.log” removed");

    // A change made since stays.
    let mut bookmarks = harness.config().places.bookmarks;
    bookmarks.push(bookmark("/var", "Variable"));
    window
        .save_config_setting("places.bookmarks", &bookmarks)
        .unwrap();

    // Undo takes the newest first, then the toast names the one before.
    assert!(window.undo_removal());
    wait("the toast of the bookmark", &|| {
        title(&window) == "Bookmark “Temp” removed"
    });
    assert_eq!(harness.config().color_rules.len(), 2);
    // The button of the toast does the same.
    let toast = window.removal_toast().unwrap();
    assert_eq!(toast.button_label().as_deref(), Some("Undo"));
    toast.emit_by_name::<()>("button-clicked", &[]);
    pump(Duration::from_millis(400));
    let labels: Vec<String> = harness
        .config()
        .places
        .bookmarks
        .into_iter()
        .map(|bookmark| bookmark.label)
        .collect();
    assert_eq!(labels, ["Temp", "Programs", "Variable"]);
    assert!(!window.undo_removal());

    // A toast that goes away gives up its own removal only.
    named(&page, "bookmark-remove")[0].emit_clicked();
    pump(Duration::from_millis(300));
    named(&page, "bookmark-remove")[0].emit_clicked();
    pump(Duration::from_millis(300));
    assert_eq!(title(&window), "Bookmark “Programs” removed");
    window.removal_toast().unwrap().dismiss();
    wait("the one before", &|| {
        title(&window) == "Bookmark “Temp” removed"
    });

    // Closing Preferences moves the toast to the window.
    close();
    pump(Duration::from_millis(800));
    assert_eq!(title(&window), "Bookmark “Temp” removed");
    assert!(window.undo_removal());
    assert_eq!(harness.config().places.bookmarks[0].label, "Temp");
    assert_eq!(harness.config().places.bookmarks.len(), 2);
    let _ = std::fs::remove_dir_all(&harness.directory);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn removed_shortcuts_come_back_unless_taken() {
    let harness = Harness::new("rmshortcut");
    let window = harness.window(1100);
    let (close, page) = crate::settings::test_open_page(&window, "keyboard");
    pump(Duration::from_millis(500));
    let remove = all::<adw::ActionRow>(&page)
        .into_iter()
        .filter(|row| row.title() == "Copy")
        .find_map(|row| {
            all::<gtk::Button>(row.upcast_ref())
                .into_iter()
                .find(|button| button.tooltip_text().as_deref() == Some("Remove shortcuts"))
        })
        .expect("the row of Copy");
    remove.emit_clicked();
    pump(Duration::from_millis(400));
    assert_eq!(
        harness.config().keymap.bindings["file.copy"],
        Vec::<String>::new()
    );
    assert_eq!(title(&window), "Shortcuts of “Copy” removed");
    assert!(!remove.is_sensitive());
    assert!(window.undo_removal());
    pump(Duration::from_millis(400));
    assert!(!harness.config().keymap.bindings.contains_key("file.copy"));
    assert!(remove.is_sensitive(), "the row shows the shortcut again");

    // F5 given to another command meanwhile stays there, and lcmd says so.
    remove.emit_clicked();
    pump(Duration::from_millis(300));
    let mut bindings = harness.config().keymap.bindings;
    bindings.insert("file.move".to_owned(), vec!["F5".to_owned()]);
    window
        .save_config_setting("keymap.bindings", &bindings)
        .unwrap();
    assert!(window.undo_removal());
    pump(Duration::from_millis(400));
    let bindings = harness.config().keymap.bindings;
    assert_eq!(bindings["file.copy"], Vec::<String>::new());
    assert_eq!(bindings["file.move"], ["F5"]);
    close();
    let _ = std::fs::remove_dir_all(&harness.directory);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_location_without_a_password_goes_without_a_question() {
    let harness = Harness::new("rmlocation");
    let window = harness.window(1100);
    let before = harness.config().network.locations;
    crate::network::net_locations::open(&window);
    wait("the manager", &|| window.visible_dialog().is_some());
    pump(Duration::from_millis(500));
    let dialog = window.visible_dialog().unwrap();
    let delete = all::<gtk::Button>(dialog.upcast_ref())
        .into_iter()
        .find(|button| button.tooltip_text().as_deref() == Some("Delete location (Delete)"))
        .unwrap();
    delete.emit_clicked();
    pump(Duration::from_millis(400));
    assert_eq!(
        window.visible_dialog().as_ref(),
        Some(&dialog),
        "no question"
    );
    assert_eq!(harness.config().network.locations.len(), 1);
    assert_eq!(title(&window), "Location “alpha” removed");
    let toast_shows = all::<adw::ToastOverlay>(dialog.upcast_ref()).len();
    assert_eq!(toast_shows, 1, "the manager shows the toast");
    screenshot("removed-location");
    assert!(window.undo_removal());
    pump(Duration::from_millis(400));
    assert_eq!(harness.config().network.locations, before);
    let list = &all::<gtk::ListBox>(dialog.upcast_ref())[0];
    assert_eq!(list.selected_row().map(|row| row.index()), Some(0));
    dialog.force_close();
    let _ = std::fs::remove_dir_all(&harness.directory);
}

fn pictures(width: i32, dark: bool, name: &str) {
    let harness = Harness::new(name);
    let window = harness.window(width);
    // After the window: it applies the style of the configuration.
    adw::StyleManager::default().set_color_scheme(if dark {
        adw::ColorScheme::ForceDark
    } else {
        adw::ColorScheme::ForceLight
    });
    let tag = format!("{}-{width}", if dark { "dark" } else { "light" });
    // In the panels.
    window.remove_entry(None, |config| {
        lcmd_core::removal::remove_bookmark(config, 1)
    });
    pump(Duration::from_millis(600));
    screenshot(&format!("removed-panels-{tag}"));
    window.undo_removal();
    // In Preferences.
    let (close, page) = crate::settings::test_open_page(&window, "places");
    pump(Duration::from_millis(800));
    named(&page, "bookmark-remove")[0].emit_clicked();
    pump(Duration::from_millis(600));
    screenshot(&format!("removed-preferences-{tag}"));
    window.undo_removal();
    close();
    pump(Duration::from_millis(500));
    // In the Places popup.
    let popup = window.places_popover_for(Side::Left);
    popup.popup();
    wait("Places", &|| popup.is_mapped());
    pump(Duration::from_millis(500));
    let remove = all::<gtk::Button>(popup.upcast_ref())
        .into_iter()
        .find(|button| button.tooltip_text().as_deref() == Some("Remove (Delete)"))
        .unwrap();
    remove.emit_clicked();
    pump(Duration::from_millis(800));
    assert!(popup.is_mapped());
    assert_eq!(title(&window), "Bookmark “Temp” removed");
    screenshot(&format!("removed-places-{tag}"));
    // Closing the popup leaves the toast in the window.
    popup.popdown();
    pump(Duration::from_millis(800));
    assert_eq!(title(&window), "Bookmark “Temp” removed");
    assert!(window.removal_toast().is_some());
    let _ = std::fs::remove_dir_all(&harness.directory);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_toast_in_the_light_style() {
    pictures(1100, false, "rmlight");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_toast_in_the_dark_style() {
    pictures(1100, true, "rmdark");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_toast_in_a_phone_sized_window() {
    pictures(360, false, "rmnarrow");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn ctrl_z_in_preferences_takes_the_removal_back() {
    let harness = Harness::new("rmkey");
    let window = harness.window(1100);
    let (close, page) = crate::settings::test_open_page(&window, "places");
    pump(Duration::from_millis(500));
    let before = harness.config().places.bookmarks;
    let button = named(&page, "bookmark-remove")[0].clone();
    button.grab_focus();
    button.emit_clicked();
    pump(Duration::from_millis(400));
    assert_eq!(harness.config().places.bookmarks.len(), 1);
    let status = crate::tests::test_input::command("send_keys")
        .arg("Control_L+z")
        .status()
        .expect("python3");
    assert!(status.success(), "key injection failed");
    wait("the bookmark", &|| {
        harness.config().places.bookmarks == before
    });
    close();
    let _ = std::fs::remove_dir_all(&harness.directory);
}
