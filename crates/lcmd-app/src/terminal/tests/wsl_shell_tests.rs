//! GUI test of a WSL shell in the terminal panel, with a stand-in for
//! `wsl.exe` (`tests/fixtures/wsl`) that runs a real shell here: the panel's
//! "Windows" folder is mounted at another path in the "distribution".
//! Ignored: each GUI test runs in its own process.

use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side, wsl::Distribution};
use libadwaita as adw;

use crate::tests::patience::PATIENCE;
use crate::window::{LcmdWindow, WindowOptions};

fn pump(done: impl Fn() -> bool) -> bool {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn settle() {
    let deadline = Instant::now() + Duration::from_millis(700);
    pump(|| Instant::now() > deadline);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn a_wsl_shell_follows_the_panels_with_its_own_paths() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.wslshelltest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();

    let root: PathBuf = std::env::temp_dir().join(format!("lcmd-wsl-gui-{}", std::process::id()));
    let (home, drive, mount) = (root.join("home"), root.join("drive"), root.join("mnt"));
    let (folder, other, outside) = (drive.join("a b"), drive.join("other"), root.join("outside"));
    for directory in [&home, &folder, &other, &outside, &root.join("config")] {
        std::fs::create_dir_all(directory).unwrap();
    }
    std::fs::write(folder.join("it's.txt"), "x").unwrap();
    std::os::unix::fs::symlink(&drive, &mount).unwrap();
    std::fs::write(
        root.join("mounts"),
        format!("{} {} drvfs rw 0 0\n", drive.display(), mount.display()),
    )
    .unwrap();
    let variables = [
        ("HOME", home.clone()),
        ("LCMD_TEST_SHELL", PathBuf::from("/usr/bin/bash")),
        ("LCMD_WSL_MOUNTS", root.join("mounts")),
        ("LCMD_TEST_DRIVE", drive.clone()),
        ("LCMD_TEST_MOUNT", mount.clone()),
    ]
    .map(|(name, value)| format!("export {name}='{}'\n", value.display()))
    .concat();
    std::fs::write(root.join("env"), variables).unwrap();
    std::os::unix::fs::symlink(
        std::env::current_dir()
            .unwrap()
            .join("tests/fixtures/wsl/wsl"),
        root.join("wsl"),
    )
    .unwrap();
    let distributions = vec![Distribution {
        name: "Test".into(),
        first_run: false,
    }];
    lcmd_core::wsl::set_stand_in(Some((root.join("wsl"), distributions)));
    assert!(
        lcmd_core::shells::installed_shells()
            .iter()
            .any(|shell| shell.command == "wsl:Test" && shell.label == "Test (WSL)")
    );

    let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&folder), Location::local(&folder)),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1100, 700);
    window.present();
    window
        .save_config_setting("terminal.shell", &"wsl:Test")
        .unwrap();
    let panel = || window.location(Side::Left);
    let text = || window.terminal_text_for_smoke().unwrap_or_default();
    window.toggle_terminal();
    assert!(pump(|| window.terminal_is_idle() && text().contains('$')));
    settle();

    // Runs `line` from the command line.
    let run = |line: &str| {
        let entry = window.command_line().unwrap().entry().clone();
        entry.set_text(line);
        entry.emit_activate();
    };
    let written = |file: PathBuf, expected: &std::path::Path| {
        let expected = format!("{}\n", expected.display());
        assert!(
            pump(|| std::fs::read_to_string(&file).is_ok_and(|text| text == expected)),
            "{file:?}: {:?}\n{}",
            std::fs::read_to_string(&file),
            text()
        );
        // Until the next prompt is reported the shell counts as busy.
        assert!(pump(|| window.terminal_is_idle()));
    };
    // The shell started in the panel's folder, by the distribution's path.
    run("pwd >here");
    written(folder.join("here"), &mount.join("a b"));

    // Output that poses as a report: a title with a mount table that leads
    // elsewhere, with no token and with a wrong one. While a command runs,
    // it neither moves the panel nor ends the command.
    let forged = format!(
        "/x#lcmd-ack=0&lcmd-shell=bash&lcmd-mounts={}%20/x%20drvfs%20rw%200%200%0A",
        outside.display()
    );
    let print = |title: &str| format!("printf '\\033]2;%s\\007' '{title}'\n");
    let script = [
        print(&format!("lcmd9:wsl:{forged}")),
        print(&format!("lcmd9:wsl:0123456789abcdef:{forged}")),
        format!("touch '{}'\nsleep 3\n", root.join("forged").display()),
    ]
    .concat();
    std::fs::write(root.join("forge"), script).unwrap();
    run(&format!("sh '{}'", root.join("forge").display()));
    assert!(pump(|| root.join("forged").exists()), "{}", text());
    settle();
    assert_eq!(panel(), Location::local(&folder));
    assert!(!window.terminal_is_idle());
    assert!(pump(|| window.terminal_is_idle()));
    // A busy report that is not the shell's does not make an idle one busy.
    let script = [
        "sleep 1\n".to_owned(),
        print("lcmd:file:///#lcmd-busy"),
        print("lcmd:wsl:0123456789abcdef:#lcmd-busy"),
        format!("touch '{}'\n", root.join("busy").display()),
    ]
    .concat();
    std::fs::write(root.join("forge"), script).unwrap();
    run(&format!("sh '{}' &", root.join("forge").display()));
    assert!(pump(|| root.join("busy").exists()), "{}", text());
    settle();
    assert!(window.terminal_is_idle(), "{}", text());

    // The terminal follows the panel.
    window.dispatch(Msg::Navigate(Location::local(&other)));
    settle();
    run("pwd >here");
    written(other.join("here"), &mount.join("other"));

    // `cd` of the command line goes to the shell, and the panel follows.
    run(&format!("cd '{}'", mount.join("a b").display()));
    assert!(pump(|| panel() == Location::local(&folder)), "{}", text());
    settle();

    // Ctrl+Enter and Ctrl+Shift+Enter, with the distribution's paths.
    // The only file left, so it is under the cursor.
    std::fs::remove_file(folder.join("here")).unwrap();
    window.dispatch(Msg::Refresh);
    let selected = || window.panel(Side::Left).selected_entry();
    assert!(pump(
        || selected().is_some_and(|entry| entry.name == "it's.txt")
    ));
    let line = window.command_line().unwrap().entry().clone();
    line.set_text("");
    window.insert_into_command_line(false);
    assert_eq!(line.text(), "'it'\\''s.txt' ");
    line.set_text("");
    window.insert_into_command_line(true);
    let full = mount.join("a b").join("it's.txt");
    assert_eq!(
        line.text(),
        format!("'{}' ", full.display().to_string().replace('\'', "'\\''"))
    );

    // A folder the distribution cannot reach: the shell stays, the panel is
    // not sent back, and no command runs there.
    window.dispatch(Msg::Navigate(Location::local(&outside)));
    settle();
    assert_eq!(panel(), Location::local(&outside));
    run("pwd >stray");
    settle();
    assert_eq!(panel(), Location::local(&outside));
    assert!(!outside.join("stray").exists() && !folder.join("stray").exists());
    assert!(
        window
            .command_result()
            .is_some_and(|result| result.contains("Test")),
        "{:?}",
        window.command_result()
    );
    window.dispatch(Msg::Navigate(Location::local(&other)));
    settle();
    run("pwd >again");
    written(other.join("again"), &mount.join("other"));

    // Leaving a drive: the shell is sent off it.
    let left = window.leave_terminal_dir(&|path| path.starts_with(&other), &folder);
    assert_eq!(left, crate::places::drives::TerminalLeave::Moved);
    assert!(pump(|| !window.terminal_is_leaving()));

    // The distribution is gone: it is said in the panel, nothing else starts.
    lcmd_core::wsl::set_stand_in(Some((root.join("wsl"), Vec::new())));
    window.stop_terminal();
    window.toggle_terminal();
    window.toggle_terminal();
    assert_eq!(window.running_distribution(), None);
    let message = window.terminal_missing_text();
    assert!(message.is_some_and(|message| message.contains("Test")));

    lcmd_core::wsl::set_stand_in(None);
    window.close();
    std::fs::remove_dir_all(root).unwrap();
}
