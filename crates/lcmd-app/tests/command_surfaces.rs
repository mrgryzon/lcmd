use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use gio::prelude::*;
use gtk::prelude::*;
use lcmd_app::command_surfaces::{self, COMMANDS};
use lcmd_core::Config;

fn menu_actions(model: &gio::MenuModel, actions: &mut HashSet<(String, Option<String>)>) {
    for index in 0..model.n_items() {
        if let Some(action) = model.item_attribute_value(index, "action", None) {
            let action = action.str().expect("menu action is a string");
            let target = model
                .item_attribute_value(index, "target", None)
                .map(|target| target.str().expect("menu target is a string").to_owned());
            let unscoped = action
                .strip_prefix("win.left-")
                .or_else(|| action.strip_prefix("win.right-"));
            if unscoped == Some("sort-order") {
                // Direction radios have no command of their own; they pair with
                // the sort-by commands and only exist in the side menus.
                assert!(matches!(
                    target.as_deref(),
                    Some("ascending" | "descending")
                ));
                continue;
            }
            let canonical = match (unscoped, target.as_deref()) {
                (Some("view"), Some(target)) => target.to_owned(),
                (Some("sort"), Some(target)) => format!("sort-{target}"),
                (Some(name), _) => name.to_owned(),
                _ => action.strip_prefix("win.").unwrap().to_owned(),
            };
            assert!(
                COMMANDS.iter().any(|command| command.action == canonical),
                "unregistered menu action {action}"
            );
            assert!(
                actions.insert((action.to_owned(), target.clone())),
                "duplicate menu action {action} target {target:?}"
            );
        }
        for link in ["submenu", "section"] {
            if let Some(child) = model.item_link(index, link) {
                menu_actions(&child, actions);
            }
        }
    }
}

fn menu_labels(model: &gio::MenuModel, labels: &mut Vec<String>) {
    for index in 0..model.n_items() {
        if let Some(label) = model.item_attribute_value(index, "label", None)
            && let Some(label) = label.str()
        {
            labels.push(label.to_owned());
        }
    }
}

// Run with xvfb-run (or a real display); normal headless cargo test stays usable.
#[test]
#[ignore = "requires a graphical display"]
#[allow(clippy::too_many_lines)]
fn surfaces_dispatch_and_menu_matches_registry() {
    gtk::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    // With the commands only Windows offers.
    command_surfaces::offer_update_check_for_test();
    command_surfaces::offer_system_menu_for_test();

    let config = Config {
        toolbar: COMMANDS
            .iter()
            .filter(|command| command.action != "layout-orientation")
            .map(|command| command.id.to_owned())
            .collect(),
        ..Config::default()
    };
    let surfaces = command_surfaces::build(&config).unwrap();
    let mut menu = HashSet::new();
    menu_actions(&surfaces.menu_model, &mut menu);
    for action in ["win.show-status-bars", "win.show-tab-bars"] {
        assert!(menu.contains(&(action.to_owned(), None)));
    }
    let header_menu = surfaces.header_menu_button();
    assert_eq!(
        header_menu.menu_model().as_ref(),
        Some(&surfaces.menu_model)
    );
    assert_eq!(header_menu.tooltip_text().as_deref(), Some("Main menu"));
    assert!(header_menu.is_visible());
    let mut labels = Vec::new();
    menu_labels(&surfaces.menu_model, &mut labels);
    assert!(!labels.iter().any(|label| label == "Menu bar"));
    assert_eq!(
        &labels[..9],
        [
            "Files",
            "Mark",
            "Commands",
            "Show",
            "Left",
            "Right",
            "Network",
            "Configuration",
            "Help"
        ]
    );
    let expected: HashSet<_> = COMMANDS
        .iter()
        .flat_map(|command| {
            // Commands deliberately without a main menu item.
            if matches!(
                command.id,
                // The function-key bar button of the menu itself.
                "show.main-menu"
                    // Command palette and shortcuts only (docs/UI.md).
                    | "selection.calc-folder-sizes"
                    | "panel.clear-filter"
                    // An application action (Ctrl+Shift+J, command palette).
                    | "app.show-jobs"
                    // Beside the skin in Preferences, and in the command palette.
                    | "app.add-skin"
                    | "app.remove-skin"
                    // Act on the item under the cursor from the keyboard.
                    | "panel.insert-name"
                    | "panel.insert-path"
                    // Opens the context menu at the cursor row.
                    | "panel.context-menu"
                    | "panel.system-menu"
            ) {
                return Vec::new();
            }
            if matches!(
                command.action,
                "hidden"
                    | "quick-view"
                    | "brief"
                    | "full"
                    | "thumbnails"
                    | "miller"
                    | "custom"
                    | "sort-name"
                    | "sort-ext"
                    | "sort-size"
                    | "sort-date"
            ) {
                ["left", "right"]
                    .into_iter()
                    .map(|side| {
                        let (action, target) =
                            if let Some(key) = command.action.strip_prefix("sort-") {
                                ("sort", Some(key.to_owned()))
                            } else if matches!(
                                command.action,
                                "brief" | "full" | "thumbnails" | "miller" | "custom"
                            ) {
                                ("view", Some(command.action.to_owned()))
                            } else {
                                (command.action, None)
                            };
                        (format!("win.{side}-{action}"), target)
                    })
                    .collect::<Vec<_>>()
            } else {
                vec![(
                    format!("win.{}", command.action),
                    command.target().map(str::to_owned),
                )]
            }
        })
        .collect();
    assert_eq!(menu, expected);
    for (orientation, expected) in [
        (gtk::Orientation::Vertical, ["Top", "Bottom"]),
        (gtk::Orientation::Horizontal, ["Left", "Right"]),
    ] {
        command_surfaces::update_panel_menu_labels(&surfaces.menu_model, orientation);
        let mut labels = Vec::new();
        menu_labels(&surfaces.menu_model, &mut labels);
        assert_eq!(&labels[4..6], expected);
        let mut updated = HashSet::new();
        menu_actions(&surfaces.menu_model, &mut updated);
        assert_eq!(updated, menu);
    }

    let window = gtk::Window::new();
    let group = gio::SimpleActionGroup::new();
    let calls = Rc::new(RefCell::new(Vec::new()));
    for command in COMMANDS
        .iter()
        .filter(|command| command.action != "layout-orientation")
    {
        let action = gio::SimpleAction::new(command.action, None);
        let calls = calls.clone();
        let id = command.id;
        action.connect_activate(move |_, _| calls.borrow_mut().push(id));
        group.add_action(&action);
    }
    window.insert_action_group("win", Some(&group));
    let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
    container.append(&surfaces.toolbar);
    container.append(&surfaces.button_bar);
    window.set_child(Some(&container));
    let mut child = surfaces.toolbar.first_child();
    for command in COMMANDS
        .iter()
        .filter(|command| command.action != "layout-orientation")
    {
        let button = child.unwrap().downcast::<gtk::Button>().unwrap();
        assert_eq!(
            button.action_name().as_deref(),
            Some(format!("win.{}", command.action).as_str())
        );
        button.emit_clicked();
        assert_eq!(calls.borrow().last().copied(), Some(command.id));
        child = button.next_sibling();
    }
    assert!(child.is_none());
    let first = surfaces
        .button_bar
        .first_child()
        .unwrap()
        .downcast::<gtk::Button>()
        .unwrap();
    assert_eq!(first.label().as_deref(), Some("F1 Help"));
    assert!(first.is_sensitive());
    first.emit_clicked();
    assert_eq!(calls.borrow().last().copied(), Some("help.contents"));
    let mut child = first.next_sibling();
    for id in [
        "file.rename",
        "file.view",
        "file.edit",
        "file.copy",
        "file.move",
        "file.mkdir",
        "file.delete",
        "show.main-menu",
    ] {
        let button = child.unwrap().downcast::<gtk::Button>().unwrap();
        if id == "show.main-menu" {
            assert_eq!(button.label().as_deref(), Some("F9 Menu"));
        }
        button.emit_clicked();
        assert_eq!(calls.borrow().last().copied(), Some(id));
        child = button.next_sibling();
    }
    assert!(child.is_none());

    let mut swapped = Config::default();
    swapped
        .keymap
        .bindings
        .insert("show.main-menu".into(), vec!["F1".into()]);
    swapped
        .keymap
        .bindings
        .insert("help.contents".into(), vec!["F9".into()]);
    let custom = command_surfaces::build(&swapped).unwrap();
    container.append(&custom.button_bar);
    // The bar has one fixed slot per F-key, so the swapped bar reads
    // "F1 Menu, F3 View, ..., F9 Help": find the buttons by label.
    let button_with_label = |label: &str| {
        let mut child = custom.button_bar.first_child();
        while let Some(widget) = child {
            let button = widget.downcast::<gtk::Button>().unwrap();
            if button.label().as_deref() == Some(label) {
                return button;
            }
            child = button.next_sibling();
        }
        panic!("no {label} button on the function-key bar");
    };
    let menu = button_with_label("F1 Menu");
    let help = button_with_label("F9 Help");
    menu.emit_clicked();
    assert_eq!(calls.borrow().last().copied(), Some("show.main-menu"));
    help.emit_clicked();
    assert_eq!(calls.borrow().last().copied(), Some("help.contents"));

    check_defaults();
    check_menu_accels();
    check_orientations(&group, &container, &calls);
    #[cfg(unix)]
    check_persisted_button_bar();
}

#[cfg(unix)]
fn check_persisted_button_bar() {
    let root = std::env::temp_dir().join(format!("lcmd-bar-{}", std::process::id()));
    let cases: [(&str, &[&str]); 3] = [
        (
            "version = 2\n",
            &[
                "F1 Help",
                "F2 Rename",
                "F3 View",
                "F4 Edit",
                "F5 Copy",
                "F6 Move",
                "F7 New folder",
                "F8 Delete",
                "F9 Menu",
            ],
        ),
        (
            "version = 3\n[keymap.bindings]\n'file.copy' = ['F12']\n",
            &[
                "F1 Help",
                "F2 Rename",
                "F3 View",
                "F4 Edit",
                "F6 Move",
                "F7 New folder",
                "F8 Delete",
                "F9 Menu",
            ],
        ),
        (
            "version = 3\n[keymap.bindings]\n'help.about' = ['F2']\n'file.rename-inline' = []\n'file.copy' = []\n",
            &[
                "F1 Help",
                "F2 About",
                "F3 View",
                "F4 Edit",
                "F6 Move",
                "F7 New folder",
                "F8 Delete",
                "F9 Menu",
            ],
        ),
    ];
    for (case, (contents, expected)) in cases.into_iter().enumerate() {
        // An old single-file configuration, migrated when opened.
        let path = root.join(format!("case-{case}"));
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("lcmd.toml"), contents).unwrap();
        let store = lcmd_core::ConfigStore::open_at(&path).unwrap();
        assert!(store.diagnostic().is_none());
        let surfaces = command_surfaces::build(store.config()).unwrap();
        let window = gtk::Window::new();
        window.set_child(Some(&surfaces.button_bar));
        window.present();
        let context = glib::MainContext::default();
        while context.pending() {
            context.iteration(false);
        }
        let mut labels = Vec::new();
        let mut child = surfaces.button_bar.first_child();
        while let Some(widget) = child {
            let button = widget.downcast::<gtk::Button>().unwrap();
            assert!(button.is_mapped(), "button is not rendered");
            labels.push(button.label().unwrap().to_string());
            child = button.next_sibling();
        }
        assert_eq!(labels, expected);
        let reopened = lcmd_core::ConfigStore::open_at(&path).unwrap();
        assert_eq!(reopened.config().keymap, store.config().keymap);
        window.close();
    }
    std::fs::remove_dir_all(root).unwrap();
}

fn menu_accels(
    model: &gio::MenuModel,
    side_menu: bool,
    accels: &mut Vec<(String, Option<String>, bool)>,
) {
    for index in 0..model.n_items() {
        let side = side_menu
            || model
                .item_attribute_value(index, "panel-side", None)
                .is_some();
        if let Some(action) = model.item_attribute_value(index, "action", None) {
            let accel = model
                .item_attribute_value(index, "accel", None)
                .and_then(|accel| accel.str().map(str::to_owned));
            accels.push((action.str().unwrap().to_owned(), accel, side));
        }
        for link in ["submenu", "section"] {
            if let Some(child) = model.item_link(index, link) {
                menu_accels(&child, side, accels);
            }
        }
    }
}

fn accel_of(model: &gio::MenuModel, action: &str) -> Option<String> {
    let mut accels = Vec::new();
    menu_accels(model, false, &mut accels);
    accels
        .into_iter()
        .find(|(name, _, side)| name == action && !side)
        .unwrap_or_else(|| panic!("{action} is not in the menu"))
        .1
}

fn check_menu_accels() {
    let defaults = command_surfaces::build(&Config::default()).unwrap();
    let menu = &defaults.menu_model;
    for (action, accel) in [
        ("win.copy", Some("F5")),
        ("win.view", Some("F3")),
        ("win.clipboard-copy", Some("<Control>c")),
        ("win.toggle-terminal", Some("<Control>grave")),
        ("win.shortcuts", Some("<Control>question")),
        ("win.preferences", Some("<Control>comma")),
        ("win.show-problems", None),
    ] {
        assert_eq!(accel_of(menu, action).as_deref(), accel, "{action}");
    }
    let mut all = Vec::new();
    menu_accels(menu, false, &mut all);
    assert!(
        all.iter()
            .all(|(_, accel, _)| accel.as_deref() != Some("F10"))
    );
    // Side-specific Left/Right items act on that side, not the active panel.
    assert!(
        all.iter()
            .filter(|(_, _, side)| *side)
            .all(|(_, accel, _)| accel.is_none())
    );
    for (_, accel, _) in &all {
        if let Some(accel) = accel {
            assert!(gtk::accelerator_parse(accel).is_some(), "{accel}");
        }
    }

    // A customized keymap shows its first binding; disabled ones show none,
    // and re-applying updates the existing model in place.
    let configured = std::collections::BTreeMap::from([
        (
            "file.copy".to_owned(),
            vec!["F12".to_owned(), "<Control>F12".to_owned()],
        ),
        ("file.view".to_owned(), Vec::new()),
    ]);
    command_surfaces::apply_menu_accels(menu, &configured);
    assert_eq!(accel_of(menu, "win.copy").as_deref(), Some("F12"));
    assert_eq!(accel_of(menu, "win.view"), None);
    assert_eq!(accel_of(menu, "win.move").as_deref(), Some("F6"));
    command_surfaces::apply_menu_accels(menu, &std::collections::BTreeMap::new());
    assert_eq!(accel_of(menu, "win.copy").as_deref(), Some("F5"));
    assert_eq!(accel_of(menu, "win.view").as_deref(), Some("F3"));
    let mut labels = Vec::new();
    menu_labels(menu, &mut labels);
    assert_eq!(&labels[..2], ["Files", "Mark"]);
}

fn check_defaults() {
    let defaults = command_surfaces::build(&Config::default()).unwrap();
    // The toolbar ends with View mode, Quick filter and Search files.
    let files = defaults.toolbar.last_child().unwrap();
    let filter = files.prev_sibling().unwrap();
    let view_mode = filter.prev_sibling().unwrap();
    let view_mode = view_mode.downcast::<gtk::MenuButton>().unwrap();
    assert_eq!(view_mode.tooltip_text().as_deref(), Some("View mode"));
    let view_menu = view_mode.menu_model().unwrap();
    let actions = [
        "win.brief",
        "win.full",
        "win.thumbnails",
        "win.miller",
        "win.custom",
    ];
    assert_eq!(view_menu.n_items(), 5);
    for (index, action) in actions.iter().enumerate() {
        let value = view_menu
            .item_attribute_value(i32::try_from(index).unwrap(), "action", None)
            .unwrap();
        assert_eq!(value.str(), Some(*action));
    }
    for (button, action, title) in [
        (filter, "win.search", "Quick filter"),
        (files, "win.file-search", "Search files"),
    ] {
        let button = button.downcast::<gtk::Button>().unwrap();
        assert_eq!(button.action_name().as_deref(), Some(action));
        assert_eq!(button.tooltip_text().as_deref(), Some(title));
    }
}

fn check_orientations(
    group: &gio::SimpleActionGroup,
    container: &gtk::Box,
    calls: &Rc<RefCell<Vec<&'static str>>>,
) {
    let action = gio::SimpleAction::new("layout-orientation", Some(glib::VariantTy::STRING));
    let orientation_calls = calls.clone();
    action.connect_activate(move |_, target| {
        orientation_calls
            .borrow_mut()
            .push(match target.and_then(glib::Variant::str) {
                Some("auto") => "show.layout-auto",
                Some("horizontal") => "show.layout-horizontal",
                Some("vertical") => "show.layout-vertical",
                value => panic!("unexpected orientation {value:?}"),
            });
    });
    group.add_action(&action);
    let orientation = command_surfaces::build(&Config {
        toolbar: [
            "show.layout-auto",
            "show.layout-horizontal",
            "show.layout-vertical",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
        ..Config::default()
    })
    .unwrap();
    container.append(&orientation.toolbar);
    let mut child = orientation.toolbar.first_child();
    for id in [
        "show.layout-auto",
        "show.layout-horizontal",
        "show.layout-vertical",
    ] {
        let button = child.unwrap().downcast::<gtk::Button>().unwrap();
        button.emit_clicked();
        assert_eq!(calls.borrow().last().copied(), Some(id));
        child = button.next_sibling();
    }
}
