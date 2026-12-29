//! GUI test of running programs with Enter: the launch rules choose between an
//! external terminal (here a stub that records its arguments), an independent
//! process and the document route; the built-in terminal is never used.
//! Ignored: each GUI test runs in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Side};
use libadwaita as adw;
use libadwaita::prelude::*;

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

fn pump_until(what: &str, predicate: &dyn Fn() -> bool) {
    let deadline = std::time::Instant::now() + PATIENCE;
    while !predicate() && std::time::Instant::now() < deadline {
        pump(Duration::from_millis(20));
    }
    assert!(predicate(), "timed out waiting for {what}");
}

/// Writes an executable file with `content` (made by another process so that
/// no open write handle of this one makes the exec fail with "text file busy").
fn install(path: &Path, content: &str, mode: &str) {
    let staging = path.with_extension("staging");
    std::fs::write(&staging, content).unwrap();
    let status = std::process::Command::new("install")
        .args(["-m", mode])
        .args([&staging, path])
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::remove_file(staging).unwrap();
}

fn select(window: &LcmdWindow, name: &str) {
    let panel = window.panel(Side::Left);
    pump_until(&format!("{name} listed"), &|| {
        (0..panel.selection().n_items()).any(|index| {
            panel
                .selection()
                .item(index)
                .and_downcast::<crate::panel::EntryObject>()
                .is_some_and(|row| row.name() == name)
        })
    });
    let index = (0..panel.selection().n_items())
        .find(|&index| {
            panel
                .selection()
                .item(index)
                .and_downcast::<crate::panel::EntryObject>()
                .is_some_and(|row| row.name() == name)
        })
        .unwrap();
    panel.selection().set_selected(index);
}

fn wait_for(path: &Path) -> String {
    pump_until(&format!("{}", path.display()), &|| {
        std::fs::read_to_string(path).is_ok_and(|text| !text.is_empty())
    });
    std::fs::read_to_string(path).unwrap()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn enter_runs_programs_by_the_launch_rules() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.runprogram")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let root: PathBuf =
        std::env::temp_dir().join(format!("lcmd-run-program-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let files = root.join("files");
    let out = root.join("out");
    let tools = root.join("tools");
    for directory in [&files, &out, &tools, &root.join("config")] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let out_text = out.display();
    // The "terminal": records its arguments, then runs the program like a real one.
    let terminal = tools.join("terminal");
    install(
        &terminal,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{out_text}/terminal-argv.tmp'\nmv '{out_text}/terminal-argv.tmp' '{out_text}/terminal-argv'\nshift\n\"$@\"\n"
        ),
        "755",
    );
    let recorder = tools.join("recorder");
    install(
        &recorder,
        &format!("#!/bin/sh\necho \"$1\" > '{out_text}/document-opened'\n"),
        "755",
    );
    install(
        &files.join("script"),
        &format!("#!/bin/sh\npwd > '{out_text}/script-ran'\n"),
        "755",
    );
    install(
        &files.join("bg-job"),
        &format!("#!/bin/sh\necho started > '{out_text}/bg-ran'\n"),
        "755",
    );
    install(&files.join("notes.txt"), "just text\n", "755");
    install(&files.join("plain-script"), "#!/bin/sh\ntrue\n", "644");
    std::fs::write(
        root.join("config").join("desktop.toml"),
        format!(
            "[terminal]\nexternal_command = \"{}\"\n\n\
             [[associations]]\nmask = \"*.txt\"\ncommand = \"{}\"\n\n\
             [[programs.rules]]\nkind = \"script\"\nmask = \"bg*\"\naction = \"detached\"\n\n\
             [[programs.rules]]\nkind = \"script\"\naction = \"terminal\"\n",
            terminal.display(),
            recorder.display()
        ),
    )
    .unwrap();
    let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    assert_eq!(config.programs.rules.len(), 2);
    assert!(config.programs.run_on_enter);
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&files), Location::local(&files)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    pump(Duration::from_millis(500));

    // An extensionless executable script has the executable icon.
    select(&window, "script");
    let row = window
        .panel(Side::Left)
        .selection()
        .selected_item()
        .and_downcast::<crate::panel::EntryObject>()
        .unwrap();
    let icon = row.icon().expect("icon");
    let names: Vec<String> = icon
        .downcast_ref::<gio::ThemedIcon>()
        .expect("themed icon")
        .names()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(names[0], "application-x-executable", "{names:?}");
    // A script without the execute bit and a document with it keep theirs.
    for name in ["plain-script", "notes.txt"] {
        select(&window, name);
        let row = window
            .panel(Side::Left)
            .selection()
            .selected_item()
            .and_downcast::<crate::panel::EntryObject>()
            .unwrap();
        let themed = row
            .icon()
            .and_then(|icon| icon.downcast::<gio::ThemedIcon>().ok());
        assert!(
            themed.is_none_or(|icon| icon.names().iter().all(|n| n != "application-x-executable")),
            "{name}"
        );
    }

    // Enter on a script: a new external terminal window, started in the folder.
    select(&window, "script");
    window.activate_selected();
    let argv = wait_for(&out.join("terminal-argv"));
    let lines: Vec<&str> = argv.lines().collect();
    assert_eq!(&lines[..3], ["-e", "sh", "-c"], "{argv}");
    assert!(lines[3].contains("\"$0\""), "{argv}");
    assert_eq!(Path::new(lines[4]), files.join("script"), "{argv}");
    let cwd = wait_for(&out.join("script-ran"));
    assert_eq!(
        std::fs::canonicalize(cwd.trim()).unwrap(),
        std::fs::canonicalize(&files).unwrap()
    );

    // A rule that says "detached": an independent process, no terminal.
    std::fs::remove_file(out.join("terminal-argv")).unwrap();
    select(&window, "bg-job");
    window.activate_selected();
    wait_for(&out.join("bg-ran"));
    pump(Duration::from_millis(300));
    assert!(
        !out.join("terminal-argv").exists(),
        "detached used a terminal"
    );

    // A document with the execute bit opens as a document; so does Shift+Enter
    // on a program ("open as document").
    select(&window, "notes.txt");
    window.activate_selected();
    let opened = wait_for(&out.join("document-opened"));
    assert!(opened.trim().ends_with("notes.txt"), "{opened}");
    assert!(!out.join("terminal-argv").exists());

    // Without the execute bit nothing runs.
    select(&window, "plain-script");
    assert!(matches!(
        crate::launch::run_program::decide(
            &window.config_snapshot(),
            &Location::local(&files),
            &window.panel(Side::Left).selected_entry().unwrap()
        ),
        crate::launch::run_program::Decision::Document
    ));

    #[cfg(embedded_terminal)]
    assert!(!window.terminal_visible(), "the built-in terminal was used");
    window.close();
    let _ = std::fs::remove_dir_all(&root);
}

fn collect(root: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(root.clone());
    let mut child = root.first_child();
    while let Some(next) = child {
        child = next.next_sibling();
        collect(&next, out);
    }
}

fn buttons_with_tooltip(root: &gtk::Widget, tooltip: &str) -> Vec<gtk::Button> {
    let mut all = Vec::new();
    collect(root, &mut all);
    all.iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::Button>())
        .filter(|button| button.tooltip_text().as_deref() == Some(tooltip))
        .cloned()
        .collect()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn launch_rules_are_edited_in_preferences_and_saved_in_desktop_toml() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.runrules")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let root: PathBuf = std::env::temp_dir().join(format!("lcmd-run-rules-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::create_dir_all(root.join("files")).unwrap();
    let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    assert!(config.programs.run_on_enter);
    let defaults = config.programs.rules.len();
    let window = LcmdWindow::new(
        &app,
        AppState::new(
            Location::local(root.join("files")),
            Location::local(root.join("files")),
        ),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    pump(Duration::from_millis(500));
    let (close, page) = crate::settings::test_open_general(&window);
    pump(Duration::from_millis(600));

    // The switch.
    let mut all = Vec::new();
    collect(&page, &mut all);
    let switch = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::SwitchRow>())
        .find(|row| row.title() == "Run programs with Enter")
        .expect("switch")
        .clone();
    assert!(switch.is_active());
    switch.set_active(false);
    pump(Duration::from_millis(300));
    assert!(!window.config_snapshot().programs.run_on_enter);
    switch.set_active(true);
    pump(Duration::from_millis(300));

    // Add a rule, change its action, move it up, remove another.
    let add = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::Button>())
        .find(|button| button.label().as_deref() == Some("Add rule"))
        .expect("add button")
        .clone();
    add.emit_clicked();
    pump(Duration::from_millis(300));
    assert_eq!(window.config_snapshot().programs.rules.len(), defaults + 1);
    let mut all = Vec::new();
    collect(&page, &mut all);
    let dropdown = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::DropDown>())
        .rfind(|dropdown| dropdown.tooltip_text().as_deref() == Some("What Enter does"))
        .expect("action drop-down")
        .clone();
    dropdown.set_selected(3);
    pump(Duration::from_millis(300));
    let rules = window.config_snapshot().programs.rules;
    assert_eq!(rules[defaults].action, lcmd_core::LaunchAction::Open);
    let ups = buttons_with_tooltip(&page, "Move rule up");
    ups.last().expect("up button").emit_clicked();
    pump(Duration::from_millis(300));
    let rules = window.config_snapshot().programs.rules;
    assert_eq!(rules[defaults - 1].action, lcmd_core::LaunchAction::Open);
    let removes = buttons_with_tooltip(&page, "Remove rule");
    removes.first().expect("remove button").emit_clicked();
    pump(Duration::from_millis(300));
    assert_eq!(window.config_snapshot().programs.rules.len(), defaults);

    let saved = std::fs::read_to_string(root.join("config").join("desktop.toml")).unwrap();
    assert!(saved.contains("[[programs.rules]]"), "{saved}");
    assert!(saved.contains("action = \"open\""), "{saved}");
    let settings =
        std::fs::read_to_string(root.join("config").join("settings.toml")).unwrap_or_default();
    assert!(!settings.contains("programs"), "{settings}");
    close();
    window.close();
    let _ = std::fs::remove_dir_all(&root);
}

/// In the Flatpak no terminal of the system can be started: "in a terminal
/// window" means the terminal panel.
#[cfg(embedded_terminal)]
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_script_runs_in_the_terminal_panel_in_the_flatpak() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.runpanel")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let root: PathBuf = std::env::temp_dir().join(format!("lcmd-run-panel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let files = root.join("files with 'quote");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::create_dir_all(root.join("config")).unwrap();
    let ran = root.join("ran");
    install(
        &files.join("my script"),
        &format!("#!/bin/sh\npwd > '{}'\n", ran.display()),
        "755",
    );
    let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    assert_eq!(config.terminal.external_command, "");
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&files), Location::local(&files)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    pump(Duration::from_millis(500));
    crate::launch::run_program::TEST_SANDBOXED.set(true);
    select(&window, "my script");
    window.activate_selected();
    let cwd = wait_for(&ran);
    assert_eq!(
        std::fs::canonicalize(cwd.trim()).unwrap(),
        std::fs::canonicalize(&files).unwrap()
    );
    assert!(window.terminal_visible());
    pump_until("the panel has the keyboard", &|| {
        window.terminal_has_focus()
    });
    window.close();
    let _ = std::fs::remove_dir_all(&root);
}
