use crate::tests::patience::PATIENCE;
use lcmd_core::shells::Shell;
use lcmd_core::{InputContext, Keymap, SettingKind};

use super::keyboard::{captured_modifiers, configured_accelerators, find_button};
use super::pages::parse_terminal_arguments;
use super::panel_view::{column_label, move_column};
use super::rows::shell_picker_rows;
use super::*;

#[test]
fn shell_picker_selects_default_listed_shell_or_other() {
    let shell = |path: &str| Shell {
        command: path.to_owned(),
        label: path.to_owned(),
    };
    let shells = [shell("/bin/sh"), shell("/bin/bash")];
    let (labels, selected) = shell_picker_rows("", &shells, "bash");
    assert_eq!(labels, ["Default (bash)", "/bin/sh", "/bin/bash", "Other…"]);
    assert_eq!(selected, 0);
    assert_eq!(shell_picker_rows("/bin/bash", &shells, "bash").1, 2);
    assert_eq!(shell_picker_rows("/opt/zsh -l", &shells, "bash").1, 3);
    assert_eq!(shell_picker_rows("", &[], "").0, ["Default", "Other…"]);
}

#[test]
fn terminal_settings_and_shortcuts_are_readable() {
    let config = Config::default();
    assert!(bool_setting(&config, "terminal.follow_active_directory").unwrap());
    assert!(!bool_setting(&config, "terminal.keep_command_line_focus").unwrap());
    assert_eq!(text_setting(&config, "terminal.shell").unwrap(), "");
    assert_eq!(
        text_setting(&config, "terminal.external_command").unwrap(),
        ""
    );
    assert_eq!(number_setting(&config, "terminal.height").unwrap(), 240);
    assert_eq!(
        parse_terminal_arguments(r#"["-l", "two words"]"#).unwrap(),
        ["-l", "two words"]
    );
    assert!(parse_terminal_arguments("[1]").is_err());
    // A toast shows it: one line, not the parser's report with a source excerpt.
    let error = parse_terminal_arguments("abc").unwrap_err();
    assert!(!error.contains('\n') && !error.contains("abc"), "{error}");
    let mut map = Keymap::default();
    for (command, accelerators) in configured_accelerators(&config) {
        // A tool's own keys may be the panels' too.
        if !lcmd_app::command_surfaces::shortcut_scope(&command).is_empty() {
            continue;
        }
        for accelerator in accelerators {
            map.bind(InputContext::Panel, &accelerator, command.clone())
                .unwrap();
        }
    }
    assert_eq!(
        map.command_for(InputContext::Panel, "<Control>grave"),
        Some("panel.toggle-terminal")
    );
    assert_eq!(
        map.command_for(InputContext::Panel, "<Control>o"),
        Some("panel.toggle-shell")
    );
    assert_eq!(
        map.command_for(InputContext::Panel, "<Control>e"),
        Some("panel.focus-command-line")
    );
    assert_eq!(
        map.command_for(InputContext::Panel, "<Alt>F1"),
        Some("nav.places-left")
    );
    assert_eq!(
        map.command_for(InputContext::Panel, "<Alt>F2"),
        Some("nav.places-right")
    );
    // The editor shows the same bindings the window installs.
    assert_eq!(
        map.command_for(InputContext::Panel, "<Control>F5"),
        Some("panel.sort-size")
    );
    assert_eq!(
        map.command_for(InputContext::Panel, "F9"),
        Some("show.main-menu")
    );
    assert_eq!(map.command_for(InputContext::Panel, "F10"), None);
    assert_eq!(
        map.command_for(InputContext::Panel, "<Control>question"),
        Some("help.shortcuts")
    );
    assert_eq!(
        map.command_for(InputContext::Panel, "Tab"),
        Some("panel.switch-active")
    );
}

#[test]
fn layout_density_choice_is_shown_on_the_appearance_page() {
    let appearance = SettingsSchema::pages()
        .iter()
        .find(|page| page.id == "appearance")
        .unwrap();
    let setting = appearance
        .settings
        .iter()
        .find(|setting| setting.key == "appearance.layout_density")
        .unwrap();
    let SettingKind::Choice(choices) = setting.kind else {
        panic!("layout density must be a choice");
    };
    let mut config = Config::default();
    assert_eq!(
        choice_index(&config, setting.key, choices).unwrap(),
        0,
        "From the skin is the default"
    );
    config.appearance.layout_density = "compact".to_owned();
    assert_eq!(choice_index(&config, setting.key, choices).unwrap(), 2);
}

#[test]
fn column_reordering_updates_config_order() {
    let modes = Rc::new(RefCell::new(vec![lcmd_core::ViewModeConfig::default()]));
    assert_eq!(move_column(&modes, "full", "ext", "modified"), Some(3));
    let state = modes.borrow();
    let ids = state[0]
        .columns
        .iter()
        .map(|column| column.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["name", "size", "modified", "ext", "attrs",]);
}

#[test]
fn every_built_in_column_is_usual_or_can_be_added() {
    use lcmd_core::optional_columns::{OPTIONAL_COLUMNS, is_usual_column};

    // Columns of the Trash alone, which no view of the configuration has.
    let trash = ["origin", "deleted"];
    let built_in = crate::panel::COLUMN_IDS
        .into_iter()
        .filter(|id| !trash.contains(id))
        .chain(lcmd_core::custom_columns::MESSAGE_COLUMNS);
    for id in built_in {
        let optional = OPTIONAL_COLUMNS.iter().find(|column| column.id == id);
        assert_ne!(is_usual_column(id), optional.is_some(), "{id}");
    }
    crate::panel::custom_columns::compile(&[]);
    for column in OPTIONAL_COLUMNS {
        assert_eq!(column.title(), column_label(column.id), "{}", column.id);
    }
}

#[test]
fn shortcut_remap_rejects_conflicts_before_persisting() {
    let mut keymap = Keymap::default();
    keymap.bind(InputContext::Panel, "F5", "file.copy").unwrap();
    keymap.bind(InputContext::Panel, "F6", "file.move").unwrap();
    let mut remapped = Keymap::default();
    remapped
        .bind(InputContext::Panel, "F9", "file.copy")
        .unwrap();
    assert_eq!(
        remapped.command_for(InputContext::Panel, "F9"),
        Some("file.copy")
    );
    assert_eq!(remapped.command_for(InputContext::Panel, "F5"), None);
    assert!(matches!(
        keymap.bind(InputContext::Panel, "F6", "file.copy"),
        Err(lcmd_core::KeymapError::Conflict { .. })
    ));
    assert_eq!(
        keymap.command_for(InputContext::Panel, "F5"),
        Some("file.copy")
    );
}

/// An `LcmdWindow` on an isolated configuration directory.
pub(super) fn test_window(name: &str) -> (LcmdWindow, std::path::PathBuf) {
    use lcmd_core::{ConfigStore, Location};

    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = libadwaita::Application::builder()
        .application_id(format!("io.github.mrgryzon.lcmd.{name}"))
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::current_dir()
        .unwrap()
        .join(format!("target/{name}-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let store = ConfigStore::open(Some(&directory)).unwrap();
    let window = LcmdWindow::new(
        &app,
        lcmd_core::AppState::new(Location::local(&directory), Location::local(&directory)),
        crate::window::WindowOptions {
            show_parent: true,
            parallelism: 1,
            config: Config::default(),
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    std::mem::forget(app);
    (window, directory)
}

/// Runs the main loop until `done` holds (or five seconds pass).
///
/// The loop runs like the application's: it sleeps only when nothing is
/// ready. One iteration and then a sleep is too slow while something animates
/// (the spinner of a loading panel): every frame makes several sources ready,
/// and the messages of worker threads, at idle priority, never get a turn.
pub(super) fn pump(done: impl Fn() -> bool) -> bool {
    let deadline = std::time::Instant::now() + PATIENCE;
    let context = glib::MainContext::default();
    // Wakes the loop, so that `done` and the deadline are looked at.
    let tick = glib::timeout_add_local(std::time::Duration::from_millis(5), || {
        glib::ControlFlow::Continue
    });
    let mut held = done();
    while !held && std::time::Instant::now() <= deadline {
        context.iteration(true);
        held = done();
    }
    tick.remove();
    held
}

/// Lets events arrive and the layout happen where there is nothing to wait
/// for. Never `pump(|| false)`: that waits out the whole time limit.
pub(super) fn settle() {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    pump(|| std::time::Instant::now() > deadline);
}

/// Whether the widget and every ancestor up to the dialog is visible.
fn shown(widget: &impl IsA<gtk::Widget>) -> bool {
    let mut current = Some(widget.clone().upcast::<gtk::Widget>());
    while let Some(widget) = current {
        if !widget.is_visible() {
            return false;
        }
        current = widget.parent();
    }
    true
}

fn rows_in(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut rows = Vec::new();
    let mut pending = vec![root.clone()];
    while let Some(widget) = pending.pop() {
        if widget.is::<adw::ActionRow>() || widget.is::<adw::EntryRow>() {
            rows.push(widget.clone());
        }
        let mut child = widget.first_child();
        while let Some(next) = child {
            child = next.next_sibling();
            pending.push(next);
        }
    }
    rows
}

fn shown_titles(preferences: &Preferences) -> Vec<String> {
    let root: gtk::Widget = preferences.view.clone().scrolled.clone().upcast();
    rows_in(&root)
        .iter()
        .filter(|row| shown(*row))
        .filter_map(|row| {
            row.downcast_ref::<adw::PreferencesRow>()
                .map(|row| row.title().to_string())
        })
        .collect()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn preferences_sidebar_scrolls_and_search_filters() {
    use lcmd_core::ConfigStore;

    let (window, directory) = test_window("preferencesviewtest");
    let preferences = present_page(&window, None);
    let view = preferences.view.clone();
    assert!(pump(|| view.scrolled.vadjustment().page_size() > 0.0));
    settle(); // let the first layout settle
    let ids: Vec<_> = view.sections.iter().map(|section| section.id).collect();
    assert_eq!(
        ids,
        [
            "general",
            "appearance",
            "panels",
            "places",
            "toolbar",
            "user-commands",
            "keyboard",
            "file-operations",
            "archives",
            "tool-windows",
            "network",
            "terminal",
            "plugins"
        ]
        .iter()
        .copied()
        .filter(|id| ids.contains(id))
        .collect::<Vec<_>>()
    );
    assert!(ids.contains(&"terminal") && ids.contains(&"general"));
    assert_eq!(view.sidebar.selected_row().unwrap().index(), 0);

    // Activating a sidebar entry scrolls its heading into view.
    let terminal = ids.iter().position(|id| *id == "terminal").unwrap();
    view.sidebar
        .row_at_index(i32::try_from(terminal).unwrap())
        .unwrap()
        .activate();
    let adjustment = view.scrolled.vadjustment();
    let heading_in_view = || {
        let top = view.section_top(terminal).unwrap_or(f64::MAX) - adjustment.value();
        (0.0..adjustment.page_size()).contains(&top)
    };
    assert!(pump(|| adjustment.value() > 0.0 && heading_in_view()));
    assert!(pump(|| view
        .animation
        .borrow()
        .as_ref()
        .is_none_or(|a| a.state() != adw::AnimationState::Playing)));
    assert_eq!(
        view.sidebar.selected_row().unwrap().index(),
        i32::try_from(terminal).unwrap()
    );

    // Scrolling by hand moves the highlight; the top is General.
    adjustment.set_value(0.0);
    assert_eq!(view.sidebar.selected_row().unwrap().index(), 0);
    let keyboard = ids.iter().position(|id| *id == "keyboard").unwrap();
    let top = view.section_top(keyboard).unwrap();
    adjustment.set_value(top);
    assert_eq!(
        view.sidebar.selected_row().unwrap().index(),
        i32::try_from(keyboard).unwrap()
    );
    adjustment.set_value(0.0);

    // Search filters rows and sections, and dims empty sidebar entries.
    let all = shown_titles(&preferences);
    assert!(all.len() > 100, "{}", all.len());
    // Specific to the setting: "verify" alone also finds the checksum commands
    // on the keyboard page.
    preferences.search("verify files");
    let verify = shown_titles(&preferences);
    assert!(
        verify
            .iter()
            .any(|title| title == "Verify files after copying"),
        "{verify:?}"
    );
    assert!(verify.len() < 6, "{verify:?}");
    let visible: Vec<_> = view
        .sections
        .iter()
        .filter(|section| section.root.is_visible())
        .map(|section| section.id)
        .collect();
    assert_eq!(visible, ["file-operations"]);
    for section in &view.sections {
        assert_eq!(
            section.sidebar_row.is_sensitive(),
            section.id == "file-operations"
        );
    }
    assert_eq!(
        view.sidebar.selected_row().unwrap().index(),
        i32::try_from(section_index(&view, "file-operations")).unwrap()
    );

    // Keyboard commands are searchable too.
    preferences.search("Multi-rename");
    let found = shown_titles(&preferences);
    assert!(
        found
            .iter()
            .filter(|title| *title == "Multi-rename")
            .count()
            >= 1,
        "{found:?}"
    );
    let keyboard_section = &view.sections[keyboard];
    assert!(keyboard_section.root.is_visible());
    let keyboard_rows = rows_in(&keyboard_section.root.clone().upcast());
    // Exactly the commands that name the tool: "Multi-rename", "Undo last
    // multi-rename" and the keys that act inside it.
    let mut matching = Vec::new();
    for row in &keyboard_rows {
        let row_title = row
            .downcast_ref::<adw::PreferencesRow>()
            .unwrap()
            .title()
            .to_lowercase();
        let names_it = row_title.contains("multi-rename");
        assert_eq!(shown(row), names_it, "{row_title}");
        if names_it {
            matching.push(row_title);
        }
    }
    for expected in ["multi-rename", "undo last multi-rename"] {
        assert!(matching.iter().any(|t| t == expected), "{matching:?}");
    }
    assert!(matching.len() < keyboard_rows.len());

    // No match.
    preferences.search("zzzz-no-such-setting");
    assert!(view.status.is_visible() && !view.scrolled.is_visible());
    assert!(
        view.sections
            .iter()
            .all(|section| !section.sidebar_row.is_sensitive())
    );

    // Clearing restores everything.
    preferences.search("");
    assert!(!view.status.is_visible() && view.scrolled.is_visible());
    assert_eq!(shown_titles(&preferences), all);
    assert!(
        view.sections
            .iter()
            .all(|section| section.sidebar_row.is_sensitive())
    );

    // A setting toggled from the filtered view is saved.
    preferences.search("verify files");
    let root: gtk::Widget = view.scrolled.clone().upcast();
    let row = rows_in(&root)
        .into_iter()
        .filter_map(|row| row.downcast::<adw::SwitchRow>().ok())
        .find(|row| row.title() == "Verify files after copying")
        .unwrap();
    assert!(shown(&row));
    let before = window.config_snapshot().file_ops.verify_after_copy;
    row.set_active(!before);
    assert_eq!(window.config_snapshot().file_ops.verify_after_copy, !before);
    assert_eq!(
        ConfigStore::open(Some(&directory))
            .unwrap()
            .config()
            .file_ops
            .verify_after_copy,
        !before
    );

    // Reset to defaults reopens on the same section.
    preferences.search("");
    preferences.close();
    let reopened = present_page(&window, Some("file-operations"));
    assert!(pump(|| reopened.view.scrolled.vadjustment().value() > 0.0));
    assert_eq!(
        reopened.view.sidebar.selected_row().unwrap().index(),
        i32::try_from(section_index(&reopened.view, "file-operations")).unwrap()
    );
    reopened.close();
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

/// Sends real key chords (`Super_L+e`) to the X display through XTEST.
/// The position of the section `id` in the sidebar (pages come and go, so
/// tests never hard-code it).
fn section_index(view: &View, id: &str) -> usize {
    view.sections
        .iter()
        .position(|section| section.id == id)
        .unwrap_or_else(|| panic!("section {id}"))
}

fn send_keys(chords: &[&str]) {
    let status = crate::tests::test_input::command("send_keys")
        .args(chords)
        .status()
        .expect("python3");
    assert!(status.success(), "key injection failed");
    settle();
}

fn row_button(root: &gtk::Widget, title: &str, label: &str) -> gtk::Button {
    let row = rows_in(root)
        .into_iter()
        .find(|row| {
            row.downcast_ref::<adw::PreferencesRow>()
                .is_some_and(|row| row.title() == title)
        })
        .unwrap_or_else(|| panic!("row {title}"));
    find_button(&row, label).unwrap_or_else(|| panic!("button {label} in {title}"))
}

#[test]
fn captured_modifiers_collapse_super_meta_and_hyper() {
    use gtk::gdk::ModifierType as M;
    assert_eq!(captured_modifiers(M::SUPER_MASK), M::SUPER_MASK);
    assert_eq!(
        captured_modifiers(M::SUPER_MASK | M::META_MASK),
        M::SUPER_MASK
    );
    assert_eq!(
        captured_modifiers(M::CONTROL_MASK | M::SUPER_MASK | M::META_MASK | M::HYPER_MASK),
        M::CONTROL_MASK | M::SUPER_MASK
    );
    assert_eq!(captured_modifiers(M::META_MASK), M::SUPER_MASK);
    assert_eq!(captured_modifiers(M::HYPER_MASK), M::SUPER_MASK);
    // Meta sharing the Alt modifier stays plain Alt.
    assert_eq!(captured_modifiers(M::ALT_MASK | M::META_MASK), M::ALT_MASK);
    assert_eq!(
        captured_modifiers(M::ALT_MASK | M::SUPER_MASK | M::META_MASK),
        M::ALT_MASK | M::SUPER_MASK
    );
    assert_eq!(
        captured_modifiers(M::SHIFT_MASK | M::LOCK_MASK),
        M::SHIFT_MASK
    );
}

/// Needs `Super_L` on Mod4, which the container's Xvfb default map has
/// (keycode 133); no xmodmap setup is required. Not run on Windows, where
/// the shell reserves the Windows key combinations.
#[cfg(unix)]
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn windows_key_can_be_captured_saved_and_triggers_the_command() {
    use lcmd_core::ConfigStore;

    let (window, directory) = test_window("superkeytest");
    assert!(pump(|| window.is_mapped()));
    settle();
    let preferences = present_page(&window, Some("keyboard"));
    settle();
    let root: gtk::Widget = preferences.view.sections[section_index(&preferences.view, "keyboard")]
        .root
        .clone()
        .upcast();
    let bound = |id: &str| window.config_snapshot().keymap.bindings.get(id).cloned();
    let capture_open = || {
        preferences
            .capture
            .borrow()
            .as_ref()
            .is_some_and(|(d, _)| d.is_mapped())
    };
    let only_one = || window.layout().shown_side().is_some();
    let initially = only_one();

    let button = row_button(&root, "Show only active panel", "Unassigned");
    button.emit_clicked();
    assert!(pump(capture_open));
    settle();
    // The Windows key alone commits nothing.
    send_keys(&["Super_L"]);
    assert!(capture_open(), "Super alone must not close the capture");
    assert_eq!(bound("show.single-panel"), None);
    // Ctrl+Super+Left is recorded as a Ctrl+Super combination.
    send_keys(&["Control_L+Super_L+Left"]);
    assert!(pump(|| bound("show.single-panel").is_some()));
    assert_eq!(
        bound("show.single-panel"),
        Some(vec!["<Ctrl><Super>Left".to_owned()])
    );
    let label = button.label().unwrap().to_string();
    assert!(label.contains("Super") && label.contains("Ctrl"), "{label}");
    assert!(
        !label.contains("Meta") && !label.contains("Hyper"),
        "{label}"
    );

    // Super+e replaces it; Meta/Hyper never show up in the saved text.
    button.emit_clicked();
    assert!(pump(capture_open));
    settle();
    send_keys(&["Super_L+e"]);
    assert!(pump(
        || bound("show.single-panel") == Some(vec!["<Super>e".to_owned()])
    ));
    assert_eq!(
        bound("show.single-panel"),
        Some(vec!["<Super>e".to_owned()])
    );
    assert_eq!(button.label().unwrap(), "Super+E");
    assert_eq!(
        ConfigStore::open(Some(&directory))
            .unwrap()
            .config()
            .keymap
            .bindings
            .get("show.single-panel"),
        Some(&vec!["<Super>e".to_owned()])
    );

    // Another command cannot take the same Super combination.
    let other = row_button(&root, "Function-key bar", "Unassigned");
    other.emit_clicked();
    assert!(pump(capture_open));
    settle();
    send_keys(&["Super_L+e"]);
    assert!(pump(|| {
        preferences
            .capture
            .borrow()
            .as_ref()
            .is_some_and(|(d, _)| d.body().contains("already used by"))
    }));
    let body = preferences
        .capture
        .borrow()
        .as_ref()
        .map(|(d, _)| d.body())
        .unwrap();
    assert!(
        body.contains("already used by") && body.contains("Show only active panel"),
        "{body}"
    );
    assert_eq!(bound("show.button-bar"), None);
    crate::places::gui_tests::places_tests::screenshot("super-binding-conflict");
    send_keys(&["Escape"]);
    assert!(pump(|| !capture_open()));
    button.grab_focus();
    settle();
    crate::places::gui_tests::places_tests::screenshot("super-binding-keyboard-page");

    // Close Preferences and press the combination: the command runs.
    preferences.close();
    settle();
    window.panel(window.active()).view().grab_focus();
    settle();
    send_keys(&["Super_L+e"]);
    assert!(
        pump(|| only_one() != initially),
        "Super+E did not toggle single-panel mode"
    );
    send_keys(&["Super_L+e"]);
    assert!(pump(|| only_one() == initially));
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preferences_still_open_after_a_shortcut_changed() {
    let (window, directory) = test_window("preferencesrebindtest");
    let open = |what: &str| {
        gio::prelude::ActionGroupExt::activate_action(&window, "preferences", None);
        assert!(
            pump(|| crate::window::inline_host::top_id(&window) == Some("preferences")),
            "Preferences did not open {what}"
        );
        crate::window::inline_host::close(&window, "preferences");
        settle();
    };
    open("at start");
    window
        .save_config_setting(
            "keymap.bindings",
            &std::collections::BTreeMap::from([("file.copy".to_owned(), vec!["F12".to_owned()])]),
        )
        .unwrap();
    open("after a shortcut changed");
    window.dynamic_commands_changed();
    open("after the commands added at run time changed");
    window.close();
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn keyboard_page_lists_categories_and_rebinds_live() {
    use lcmd_core::ConfigStore;

    let (window, directory) = test_window("keyboardpagetest");
    let preferences = present_page(&window, Some("keyboard"));
    let keyboard = section_index(&preferences.view, "keyboard");
    assert_eq!(
        preferences.view.sidebar.selected_row().unwrap().index(),
        i32::try_from(keyboard).unwrap()
    );
    let section = preferences.view.sections[keyboard].clone();
    assert_eq!(section.id, "keyboard");
    let editor = &preferences;
    let root: gtk::Widget = section.root.clone().upcast();

    // The settings group (the palette's similar-terms switch, on Windows also
    // the input method switch), then one group per category, in CATEGORIES order, and a row per command.
    let rows = rows_in(&root).len();
    let ordered: Vec<_> = section
        .groups
        .borrow()
        .iter()
        .map(|group| group.widget.title().to_string())
        .collect();
    assert_eq!(&ordered[1..], lcmd_app::command_surfaces::CATEGORIES);
    assert_eq!(
        rows,
        lcmd_app::command_surfaces::registry().iter().count() + 1 + usize::from(cfg!(windows))
    );

    // Rebind Copy to the free F12 through the capture dialog.
    let copy_button = find_button(&root, "F5").expect("Copy row shows F5");
    copy_button.emit_clicked();
    let controller = editor.capture.borrow().as_ref().unwrap().1.clone();
    controller.emit_by_name::<bool>(
        "key-pressed",
        &[
            &gtk::gdk::Key::F12,
            &0_u32,
            &gtk::gdk::ModifierType::empty(),
        ],
    );
    assert_eq!(copy_button.label().as_deref(), Some("F12"));
    assert_eq!(
        window.config_snapshot().keymap.bindings.get("file.copy"),
        Some(&vec!["F12".to_owned()])
    );
    // Persisted on disk.
    assert!(
        ConfigStore::open(Some(&directory))
            .unwrap()
            .config()
            .keymap
            .bindings
            .get("file.copy")
            .is_some_and(|keys| keys == &["F12".to_owned()])
    );
    // Active: the window's shortcut controller triggers on F12, not F5.
    let triggers = |window: &LcmdWindow| {
        let mut found = Vec::new();
        let controllers = window.observe_controllers();
        for index in 0..controllers.n_items() {
            if let Some(controller) = controllers
                .item(index)
                .and_downcast::<gtk::ShortcutController>()
            {
                for index in 0..controller.n_items() {
                    if let Some(trigger) = controller
                        .item(index)
                        .and_downcast::<gtk::Shortcut>()
                        .and_then(|shortcut| shortcut.trigger())
                    {
                        found.push(trigger.to_string());
                    }
                }
            }
        }
        found
    };
    let live = triggers(&window);
    assert!(live.iter().any(|trigger| trigger == "F12"), "{live:?}");
    assert!(!live.iter().any(|trigger| trigger == "F5"), "{live:?}");

    // Reset restores the default.
    let row = copy_button.ancestor(adw::ActionRow::static_type()).unwrap();
    let reset = find_tooltip_button(&row, "Reset to default").unwrap();
    reset.emit_clicked();
    assert!(
        !window
            .config_snapshot()
            .keymap
            .bindings
            .contains_key("file.copy")
    );
    assert_eq!(copy_button.label().as_deref(), Some("F5"));
    preferences.close();
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

fn find_entry(root: &gtk::Widget, placeholder: &str) -> Option<gtk::Entry> {
    if let Ok(entry) = root.clone().downcast::<gtk::Entry>()
        && entry.placeholder_text().as_deref() == Some(placeholder)
    {
        return Some(entry);
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Some(entry) = find_entry(&widget, placeholder) {
            return Some(entry);
        }
    }
    None
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preferences_bookmark_editor_adds_renames_reorders_and_removes() {
    let (window, directory) = test_window("preferencesbookmarkstest");
    let preferences = present_page(&window, Some("places"));
    let root =
        |preferences: &Preferences| -> gtk::Widget { preferences.view.scrolled.clone().upcast() };
    let stored = || {
        window
            .config_snapshot()
            .places
            .bookmarks
            .into_iter()
            .map(|bookmark| (bookmark.location, bookmark.label))
            .collect::<Vec<_>>()
    };
    assert!(pump(
        || find_button(&root(&preferences), "Add bookmark").is_some()
    ));
    let add = |location: &str, label: &str| {
        let root = root(&preferences);
        let entry = find_entry(&root, "/path or sftp://host/path").unwrap();
        entry.set_text(location);
        find_entry(&root, "Label (optional)")
            .unwrap()
            .set_text(label);
        find_button(&root, "Add bookmark").unwrap().emit_clicked();
    };
    add("/srv/one", "One");
    add("sftp://host/two", "");
    add("/srv/one/", "again");
    assert_eq!(
        stored(),
        [
            ("/srv/one".to_owned(), "One".to_owned()),
            ("sftp://host/two".to_owned(), String::new())
        ],
        "valid bookmarks are added, a duplicate is refused"
    );
    add("relative", "");
    assert_eq!(stored().len(), 2, "relative paths are refused");

    crate::places::gui_tests::places_tests::screenshot("preferences-places");
    // Rename through the label entry, reorder and remove.
    let root_widget = root(&preferences);
    let label = find_entry(&root_widget, "two").unwrap();
    label.set_text("Second");
    label.emit_activate();
    assert_eq!(stored()[1].1, "Second");
    let root_widget = root(&preferences);
    // The first row's "Move down" swaps the two bookmarks.
    find_tooltip_button(&root_widget, "Move down")
        .unwrap()
        .emit_clicked();
    assert_eq!(stored()[0].0, "sftp://host/two");
    let root_widget = root(&preferences);
    find_tooltip_button(&root_widget, "Remove bookmark")
        .unwrap()
        .emit_clicked();
    assert_eq!(stored().len(), 1);
    assert_eq!(stored()[0].0, "/srv/one");
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

fn find_tooltip_button(root: &gtk::Widget, tooltip: &str) -> Option<gtk::Button> {
    if let Ok(button) = root.clone().downcast::<gtk::Button>()
        && button.tooltip_text().as_deref() == Some(tooltip)
    {
        return Some(button);
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Some(button) = find_tooltip_button(&widget, tooltip) {
            return Some(button);
        }
    }
    None
}

fn all_widgets(root: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    let mut child = root.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        out.push(widget.clone());
        all_widgets(&widget, out);
    }
}

fn screenshot(name: &str) {
    settle();
    if let Some(dir) = std::env::var_os("LCMD_FONT_SCREENSHOT_DIR") {
        assert!(
            std::process::Command::new("import")
                .args(["-window", "root"])
                .arg(std::path::Path::new(&dir).join(name))
                .status()
                .expect("screenshot requires ImageMagick import")
                .success()
        );
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn preferences_fonts_group_chooses_and_resets_fonts() {
    let (window, directory) = test_window("preferencesfontstest");
    // The test picks a family that ships with Linux desktops, not with Windows.
    if !gtk::prelude::WidgetExt::pango_context(&window)
        .list_families()
        .iter()
        .any(|family| family.name() == "DejaVu Serif")
    {
        eprintln!("skipped: the DejaVu Serif font is not installed");
        return;
    }
    window.set_default_size(1400, 1040);
    settle();
    let preferences = present_page(&window, Some("appearance"));
    let scrolled = preferences.view.scrolled.clone();
    assert!(pump(|| scrolled.vadjustment().page_size() > 0.0));
    settle();
    let root: gtk::Widget = scrolled.clone().upcast();
    let titles = rows_in(&root)
        .iter()
        .filter_map(|row| {
            row.downcast_ref::<adw::PreferencesRow>()
                .map(|row| row.title().to_string())
        })
        .collect::<Vec<_>>();
    for title in [
        "File list font",
        "Viewer font",
        "Terminal and command line font",
        "Path bar and status bar font",
    ] {
        assert!(titles.iter().any(|t| t == title), "{title} in {titles:?}");
    }
    // Scroll the Fonts group into view.
    let row = rows_in(&root)
        .into_iter()
        .find(|row| {
            row.downcast_ref::<adw::PreferencesRow>()
                .is_some_and(|row| row.title() == "File list font")
        })
        .unwrap();
    if let (Some(content), Some(bounds)) = (
        scrolled.child(),
        row.parent().and_then(|group| {
            let content = scrolled.child()?;
            group.compute_bounds(&content)
        }),
    ) {
        let _ = content;
        scrolled
            .vadjustment()
            .set_value(f64::from(bounds.y()) + 160.0);
    }
    screenshot("preferences-fonts.png");

    let choose_buttons = |root: &gtk::Widget| -> Vec<gtk::Button> {
        let mut all = Vec::new();
        all_widgets(root, &mut all);
        all.into_iter()
            .filter_map(|w| w.downcast::<gtk::Button>().ok())
            .filter(|b| b.label().is_some_and(|l| l.starts_with("Choose")))
            .collect()
    };
    let buttons = choose_buttons(&root);
    assert_eq!(buttons.len(), 4);
    // The viewer font opens the picker on the Monospace filter.
    buttons[1].emit_clicked();
    settle();
    let window_root: gtk::Widget = window.clone().upcast();
    let mut all = Vec::new();
    all_widgets(&window_root, &mut all);
    let monospace = all
        .iter()
        .filter_map(|w| w.clone().downcast::<gtk::ToggleButton>().ok())
        .find(|b| b.label().as_deref() == Some("Monospace"))
        .expect("picker is open");
    assert!(monospace.is_active(), "Monospace filter is preselected");
    let search = all
        .iter()
        .filter_map(|w| w.clone().downcast::<gtk::SearchEntry>().ok())
        .find(|e| e.placeholder_text().as_deref() == Some("Search fonts"))
        .expect("search entry");
    // Typing under the Monospace filter finds only monospace families.
    search.set_text("dejavu");
    settle();
    screenshot("picker-from-preferences-viewer.png");
    let all_filter = all
        .iter()
        .filter_map(|w| w.clone().downcast::<gtk::ToggleButton>().ok())
        .find(|b| b.label().as_deref() == Some("All"))
        .unwrap();
    all_filter.set_active(true);
    search.set_text("dejavu serif");
    settle();
    search.emit_by_name::<()>("activate", &[]);
    settle();
    assert!(pump(|| {
        window.config_snapshot().appearance.fonts.viewer.family == "DejaVu Serif"
    }));
    let viewer = window.config_snapshot().appearance.fonts.viewer;
    assert_eq!(viewer.family, "DejaVu Serif");
    assert!(viewer.size.is_some());
    assert!(
        window
            .config_snapshot()
            .appearance
            .fonts
            .file_list
            .is_system_default()
    );
    screenshot("preferences-fonts-viewer-chosen.png");
    // Reset returns the viewer font to the system default.
    let reset = find_tooltip_button(&root, "Use the skin's font");
    let mut resets = Vec::new();
    all_widgets(&root, &mut resets);
    let reset_viewer = resets
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .filter(|b| b.tooltip_text().as_deref() == Some("Use the skin's font"))
        .nth(1)
        .expect("viewer reset button");
    let _ = reset;
    assert!(reset_viewer.is_sensitive());
    reset_viewer.emit_clicked();
    settle();
    assert!(pump(|| {
        window
            .config_snapshot()
            .appearance
            .fonts
            .viewer
            .is_system_default()
    }));
    assert!(
        window
            .config_snapshot()
            .appearance
            .fonts
            .viewer
            .is_system_default()
    );
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preferences_viewer_open_in_choice_is_saved() {
    let (window, directory) = test_window("preferencesviewertest");
    window.set_default_size(1100, 700);
    settle();
    let preferences = present_page(&window, Some("tool-windows"));
    let scrolled = preferences.view.scrolled.clone();
    assert!(pump(|| scrolled.vadjustment().page_size() > 0.0));
    let mut all = Vec::new();
    all_widgets(&scrolled.clone().upcast(), &mut all);
    let row = all
        .iter()
        .find_map(|widget| {
            widget
                .downcast_ref::<adw::ComboRow>()
                .filter(|row| row.title() == "Open the viewer (F3)")
        })
        .expect("viewer placement row")
        .clone();
    assert_eq!(row.selected(), 0, "inside the main window by default");
    assert_eq!(
        window.config_snapshot().viewer.open_in,
        lcmd_core::ViewerOpenIn::WindowOverlay
    );
    screenshot("preferences-viewer.png");
    row.set_selected(1);
    assert!(pump(|| {
        window.config_snapshot().viewer.open_in == lcmd_core::ViewerOpenIn::SeparateWindow
    }));
    row.set_selected(0);
    assert!(pump(|| {
        window.config_snapshot().viewer.open_in == lcmd_core::ViewerOpenIn::WindowOverlay
    }));
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preferences_search_open_in_choice_is_saved() {
    let (window, directory) = test_window("preferencessearchtest");
    window.set_default_size(1100, 700);
    settle();
    let preferences = present_page(&window, Some("tool-windows"));
    let scrolled = preferences.view.scrolled.clone();
    assert!(pump(|| scrolled.vadjustment().page_size() > 0.0));
    let mut all = Vec::new();
    all_widgets(&scrolled.clone().upcast(), &mut all);
    let row = all
        .iter()
        .find_map(|widget| {
            widget
                .downcast_ref::<adw::ComboRow>()
                .filter(|row| row.title() == "Open the search (Alt+F7)")
        })
        .expect("search placement row")
        .clone();
    assert_eq!(row.selected(), 0, "inside the main window by default");
    screenshot("preferences-search.png");
    row.set_selected(1);
    assert!(pump(|| {
        window.config_snapshot().search.open_in == lcmd_core::ViewerOpenIn::SeparateWindow
    }));
    row.set_selected(0);
    assert!(pump(|| {
        window.config_snapshot().search.open_in == lcmd_core::ViewerOpenIn::WindowOverlay
    }));
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preferences_network_credential_storage_choice_is_saved() {
    use lcmd_core::network::CredentialStorage;
    let (window, directory) = test_window("preferencescredentialtest");
    window.set_default_size(1100, 700);
    settle();
    let preferences = present_page(&window, Some("network"));
    let scrolled = preferences.view.scrolled.clone();
    assert!(pump(|| scrolled.vadjustment().page_size() > 0.0));
    let mut all = Vec::new();
    all_widgets(&scrolled.clone().upcast(), &mut all);
    let row = all
        .iter()
        .find_map(|widget| {
            widget
                .downcast_ref::<adw::ComboRow>()
                .filter(|row| row.title() == "Save passwords of network locations")
        })
        .expect("credential storage row")
        .clone();
    // "Automatic" is the keyring: not offered where there is none.
    let choices: &[CredentialStorage] = if crate::network::credentials::keyring_possible() {
        &[
            CredentialStorage::Automatic,
            CredentialStorage::Encrypted,
            CredentialStorage::Never,
        ]
    } else {
        &[CredentialStorage::Encrypted, CredentialStorage::Never]
    };
    assert_eq!(
        row.model().map(|model| model.n_items() as usize),
        Some(choices.len())
    );
    assert_eq!(row.selected(), 0, "the first one by default");
    screenshot("preferences-network.png");
    for (index, expected) in (0u32..).zip(choices).cycle().skip(1).take(choices.len()) {
        row.set_selected(index);
        assert!(pump(|| {
            window.config_snapshot().network.credential_storage == *expected
        }));
    }
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn preferences_command_line_output_choice_is_saved() {
    use lcmd_core::CommandLineOutput;
    if !cfg!(embedded_terminal) {
        eprintln!("skipped: no embedded terminal, so no such setting");
        return;
    }
    let (window, directory) = test_window("preferencescmdoutputtest");
    window.set_default_size(1100, 700);
    settle();
    let preferences = present_page(&window, Some("terminal"));
    let scrolled = preferences.view.scrolled.clone();
    assert!(pump(|| scrolled.vadjustment().page_size() > 0.0));
    let mut all = Vec::new();
    all_widgets(&scrolled.clone().upcast(), &mut all);
    let row = all
        .iter()
        .find_map(|widget| {
            widget
                .downcast_ref::<adw::ComboRow>()
                .filter(|row| row.title() == "Show terminal after a command line command")
        })
        .expect("command line output row")
        .clone();
    assert_eq!(row.selected(), 1, "on error by default");
    let labels: Vec<String> = (0..3)
        .map(|index| {
            row.model()
                .and_downcast::<gtk::StringList>()
                .and_then(|model| model.string(index))
                .map(|label| label.to_string())
                .unwrap_or_default()
        })
        .collect();
    assert_eq!(
        labels,
        [
            "Don't show output",
            "Show output on error",
            "Always show output"
        ]
    );
    for (index, expected) in [
        (2, CommandLineOutput::Always),
        (0, CommandLineOutput::Never),
        (1, CommandLineOutput::OnError),
    ] {
        row.set_selected(index);
        assert!(pump(|| {
            window.config_snapshot().terminal.command_line_output == expected
        }));
    }
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn preferences_zip_name_encoding_decodes_old_zip_names() {
    use lcmd_core::{Location, Msg, Side, ZipNameEncoding};
    let (window, directory) = test_window("preferenceszipnamestest");
    window.set_default_size(1100, 700);
    // "łódź.txt" and "Wiadomości/list ł.txt" as DOS stored them in CP852.
    let archive = directory.join("MRG.ZIP");
    crate::tests::test_input::write_zip_raw(
        &archive,
        &[
            (b"\x88\xa2d\xab.txt", b"boat"),
            (b"Wiadomo\x98ci/list \x88.txt", b"letter"),
        ],
    );
    let inside = Location::Archive {
        container: Box::new(Location::local(&archive)),
        inner: lcmd_core::location::ArchivePath(std::path::PathBuf::new()),
    };
    let listed = |window: &LcmdWindow| -> Vec<String> {
        window
            .panel(Side::Left)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    };
    // Without a language (as in tests), automatic means CP437.
    window.dispatch(Msg::Navigate(inside.clone()));
    assert!(
        pump(|| listed(&window).contains(&"\u{EA}\u{F3}d\u{BD}.txt".to_owned())),
        "{:?}",
        listed(&window)
    );
    let preferences = present_page(&window, Some("archives"));
    let scrolled = preferences.view.scrolled.clone();
    assert!(pump(|| scrolled.vadjustment().page_size() > 0.0));
    let mut all = Vec::new();
    all_widgets(&scrolled.clone().upcast(), &mut all);
    let row = all
        .iter()
        .find_map(|widget| {
            widget
                .downcast_ref::<adw::ComboRow>()
                .filter(|row| row.title() == "File names in old ZIP and RAR archives")
        })
        .expect("ZIP name encoding row")
        .clone();
    assert_eq!(row.selected(), 0, "automatic by default");
    let label = |index: u32| {
        row.model()
            .and_downcast::<gtk::StringList>()
            .and_then(|model| model.string(index))
            .map(|label| label.to_string())
            .unwrap_or_default()
    };
    assert_eq!(label(0), "Automatic (from the interface language)");
    assert_eq!(label(3), "DOS Central European (CP852)");
    assert!(
        row.subtitle()
            .is_some_and(|subtitle| subtitle.contains("next opened")),
        "{:?}",
        row.subtitle()
    );
    row.set_selected(3);
    assert!(pump(|| {
        window.config_snapshot().archives.zip_name_encoding == ZipNameEncoding::Cp852
    }));
    preferences.close();
    // Opened again, the archive shows the Polish names.
    window.dispatch(Msg::Navigate(Location::local(&directory)));
    assert!(pump(|| listed(&window).contains(&"MRG.ZIP".to_owned())));
    window.dispatch(Msg::Navigate(inside));
    assert!(
        pump(|| {
            let names = listed(&window);
            names.contains(&"łódź.txt".to_owned()) && names.contains(&"Wiadomości".to_owned())
        }),
        "{:?}",
        listed(&window)
    );
    row.set_selected(0);
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

/// A user command's title may hold `&` or `<`: its shortcut row shows it.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_shortcut_row_shows_markup_characters_of_a_title() {
    use gtk::prelude::*;
    fn labels(widget: &gtk::Widget, found: &mut Vec<String>) {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            found.push(label.text().to_string());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            labels(&current, found);
            child = current.next_sibling();
        }
    }
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = libadwaita::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.rowmarkup")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-rowmarkup-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let store = lcmd_core::ConfigStore::open(Some(&directory)).unwrap();
    let config = store.config().clone();
    let location = lcmd_core::Location::local(&directory);
    let window = crate::window::LcmdWindow::new(
        &app,
        lcmd_core::AppState::new(location.clone(), location),
        crate::window::WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: std::rc::Rc::new(std::cell::RefCell::new(Some(store))),
        },
    );
    let command = lcmd_core::CommandSpec::new(
        "user.diff",
        "Diff & <merge>",
        "User commands",
        Vec::new(),
        |_| true,
    );
    let row = super::keyboard::keyboard_row(&window, &command, &std::rc::Rc::default());
    let mut found = Vec::new();
    labels(row.upcast_ref(), &mut found);
    assert!(
        found.iter().any(|label| label == "Diff & <merge>"),
        "{found:?}"
    );
    let _ = std::fs::remove_dir_all(&directory);
}

/// The switches for the built-in clients in the open Preferences.
fn network_switches(preferences: &Preferences) -> Vec<adw::SwitchRow> {
    let mut all = Vec::new();
    all_widgets(&preferences.view.scrolled.clone().upcast(), &mut all);
    all.iter()
        .filter_map(|widget| widget.downcast_ref::<adw::SwitchRow>().cloned())
        .filter(|row| row.title().contains("built-in client"))
        .collect()
}

/// Whether the open Network page has the rows that every system has.
fn has_network_basics(preferences: &Preferences) -> bool {
    let mut all = Vec::new();
    all_widgets(&preferences.view.scrolled.clone().upcast(), &mut all);
    [
        "Connection timeout (seconds)",
        "Save passwords of network locations",
    ]
    .iter()
    .all(|title| {
        all.iter().any(|widget| {
            widget
                .downcast_ref::<adw::PreferencesRow>()
                .is_some_and(|row| row.title() == *title)
        })
    })
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preferences_network_page_without_gvfs_has_no_client_switches() {
    crate::network::fake_gvfs_for_test(&[]);
    let (window, directory) = test_window("preferencesnogvfstest");
    window.set_default_size(1100, 700);
    settle();
    // The built-in clients are the only ones, so they are used, switched on or
    // not.
    for uri in ["sftp://h/", "ftp://h/", "ftps://h/", "ftpis://h/"] {
        assert!(crate::network::builtin::handles(uri), "{uri}");
    }
    assert!(!crate::network::builtin::handles("smb://h/"));
    assert!(window.lookup_action("connect-server").is_some());
    let preferences = present_page(&window, Some("network"));
    assert!(pump(|| has_network_basics(&preferences)));
    assert_eq!(network_switches(&preferences).len(), 0);
    screenshot("preferences-network-without-gvfs.png");
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

// There is no GVfs on Windows, where the built-in clients serve every address.
#[cfg(not(windows))]
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preferences_network_switch_is_offered_only_where_gvfs_has_the_protocol() {
    // GVfs with SMB and plain FTP, without SFTP and FTPS.
    crate::network::fake_gvfs_for_test(&["file", "smb", "ftp"]);
    let (window, directory) = test_window("preferencespartialgvfstest");
    window.set_default_size(1100, 700);
    settle();
    let builtin = crate::network::builtin::handles;
    assert!(builtin("sftp://h/") && builtin("ftps://h/") && builtin("ftpis://h/"));
    assert!(!builtin("ftp://h/"), "GVfs serves it and the switch is off");
    let preferences = present_page(&window, Some("network"));
    assert!(pump(|| has_network_basics(&preferences)));
    let switches = network_switches(&preferences);
    let titles: Vec<_> = switches
        .iter()
        .map(libadwaita::prelude::PreferencesRowExt::title)
        .collect();
    assert_eq!(
        titles,
        ["FTP and FTPS: use the built-in client instead of GVfs"]
    );
    assert!(!switches[0].is_active());
    switches[0].set_active(true);
    assert!(pump(|| builtin("ftp://h/")));
    switches[0].set_active(false);
    assert!(pump(|| !builtin("ftp://h/")));
    assert!(builtin("ftps://h/") && builtin("sftp://h/"));
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn a_font_size_alone_is_kept_and_applied_to_each_of_the_four_fonts() {
    use crate::appearance::font_settings::{self, FontTarget, VIEWER_CLASS};
    use lcmd_core::fonts::FontSpec;

    let (window, directory) = test_window("preferencesfontsizetest");
    window.set_default_size(1400, 1040);
    settle();
    // The command line is hidden at first.
    gio::prelude::ActionGroupExt::activate_action(&window, "show-command-line", None);
    let _preferences = present_page(&window, Some("appearance"));
    settle();
    let widgets = || {
        let mut all = Vec::new();
        all_widgets(window.upcast_ref(), &mut all);
        all
    };
    // The viewer is not open: a label of its class stands for its text.
    let probe = gtk::Window::new();
    let viewer_text = gtk::Label::new(Some("probe"));
    viewer_text.add_css_class(VIEWER_CLASS);
    probe.set_child(Some(&viewer_text));
    probe.present();
    let styled = |class: &str| -> gtk::Widget {
        if class == VIEWER_CLASS {
            return viewer_text.clone().upcast();
        }
        // A shown one where there is one: hidden labels keep their old style.
        let mut matching = widgets();
        matching.retain(|widget| widget.has_css_class(class));
        matching
            .iter()
            .find(|widget| widget.is_mapped())
            .or(matching.first())
            .cloned()
            .unwrap_or_else(|| panic!("no widget of class {class}"))
    };
    let font_of = |widget: &gtk::Widget| {
        let description = widget.pango_context().font_description().unwrap();
        (description.family().unwrap(), description.size())
    };
    let row = |target: FontTarget| -> adw::ActionRow {
        widgets()
            .into_iter()
            .filter_map(|widget| widget.downcast::<adw::ActionRow>().ok())
            .find(|row| row.title() == target.title())
            .unwrap()
    };
    let button = |root: &gtk::Widget, label: &str| -> gtk::Button {
        let mut all = Vec::new();
        all_widgets(root, &mut all);
        all.into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
            .find(|button| button.label().as_deref() == Some(label))
            .unwrap_or_else(|| panic!("no button {label}"))
    };
    // Opens the picker of `target`, selects the row `family` (or keeps the one
    // it starts on), sets the size and presses Select.
    let choose = |target: FontTarget, family: Option<&str>, size: Option<f64>| {
        button(row(target).upcast_ref(), "Choose\u{2026}").emit_clicked();
        settle();
        let all = widgets();
        let list = all
            .iter()
            .filter_map(|widget| widget.clone().downcast::<gtk::ListBox>().ok())
            .find(|list| {
                list.row_at_index(0)
                    .and_then(|row| row.child())
                    .and_downcast::<gtk::Label>()
                    .is_some_and(|label| label.text() == "From the skin")
            })
            .expect("picker is open");
        if let Some(family) = family {
            let wanted = (0..)
                .map_while(|index| list.row_at_index(index))
                .find(|row| {
                    row.child()
                        .and_downcast::<gtk::Label>()
                        .is_some_and(|label| label.text() == family)
                })
                .unwrap();
            list.select_row(Some(&wanted));
        }
        if let Some(size) = size {
            all.iter()
                .filter_map(|widget| widget.clone().downcast::<gtk::SpinButton>().ok())
                .find(|spin| spin.digits() == 1 && spin.is_mapped())
                .unwrap()
                .set_value(size);
        }
        let dialog = list.ancestor(adw::Dialog::static_type()).unwrap();
        button(&dialog, "Select").emit_clicked();
        settle();
    };
    let saved = |target: FontTarget| {
        let fonts = window.config_snapshot().appearance.fonts;
        match target {
            FontTarget::FileList => fonts.file_list,
            FontTarget::Viewer => fonts.viewer,
            FontTarget::Terminal => fonts.terminal,
            FontTarget::Interface => fonts.interface,
        }
    };

    for (target, class) in [
        (FontTarget::FileList, "lcmd-file-list"),
        (FontTarget::Viewer, VIEWER_CLASS),
        (FontTarget::Terminal, "lcmd-command-line"),
        (FontTarget::Interface, "panel-navigation"),
    ] {
        // Select without a change pins nothing.
        choose(target, None, None);
        assert_eq!(saved(target), FontSpec::default(), "{target:?}");

        let (family, size) = font_of(&styled(class));
        choose(target, None, Some(23.0));
        assert_eq!(saved(target), FontSpec::new("", Some(23.0)), "{target:?}");
        assert_eq!(
            row(target).subtitle().as_deref(),
            Some("From the skin, 23 pt")
        );
        assert!(
            pump(|| font_of(&styled(class)).1 > size),
            "{target:?} is not larger"
        );
        assert_eq!(font_of(&styled(class)).0, family, "{target:?}");

        // The dialog opens on the chosen size and keeps it.
        choose(target, None, None);
        assert_eq!(saved(target), FontSpec::new("", Some(23.0)), "{target:?}");

        choose(target, Some("System default"), None);
        assert_eq!(
            saved(target),
            FontSpec::new(lcmd_core::fonts::SYSTEM_FAMILY, Some(23.0)),
            "{target:?}"
        );
        assert!(pump(|| font_of(&styled(class)).1 > size), "{target:?}");

        // It survives a restart.
        let reopened = lcmd_core::ConfigStore::open(Some(&directory)).unwrap();
        let fonts = reopened.config().appearance.fonts.clone();
        let stored = match target {
            FontTarget::FileList => fonts.file_list,
            FontTarget::Viewer => fonts.viewer,
            FontTarget::Terminal => fonts.terminal,
            FontTarget::Interface => fonts.interface,
        };
        assert_eq!(stored, saved(target), "{target:?}");
    }
    assert!(
        font_settings::active(FontTarget::Terminal).is_some_and(|spec| spec.size == Some(23.0))
    );
    #[cfg(embedded_terminal)]
    assert_eq!(
        font_settings::terminal_description().map(|font| font.size()),
        Some(23 * gtk::pango::SCALE)
    );
    probe.close();
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}
