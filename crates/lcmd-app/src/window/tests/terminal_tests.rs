use super::*;
use std::time::Instant;

/// `terminal.color_scheme` picks the terminal's colours live, whatever the
/// app style; a terminal opened later starts with the setting. Run with
/// `LCMD_TERMINAL_BACKEND=builtin` for the built-in backend.
/// `LCMD_TERMINAL_SCHEME_SCREENSHOT_DIR` saves screenshots of each case.
#[test]
#[allow(clippy::too_many_lines)]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn terminal_color_scheme_follows_setting_and_app_style() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
    gtk::style_context_add_provider_for_display(
        &gtk::gdk::Display::default().unwrap(),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.terminalschemetest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::current_dir().unwrap().join(format!(
        "target/terminal-scheme-test-{}",
        std::process::id()
    ));
    let left = directory.join("left");
    std::fs::create_dir_all(&left).unwrap();
    let store = lcmd_core::ConfigStore::open(Some(&directory)).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&left), Location::local(&left)),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1100, 700);
    window.present();
    let style = adw::StyleManager::default();
    style.set_color_scheme(adw::ColorScheme::ForceLight);
    let context = glib::MainContext::default();
    let pump = |duration: Duration| {
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    pump(Duration::from_millis(300));
    window
        .save_config_setting("terminal.color_scheme", &"dark")
        .unwrap();
    // Opened with the saved setting: dark in a light app.
    window.toggle_terminal();
    pump(Duration::from_millis(800));
    let terminal_dark = || {
        window
            .imp()
            .terminal
            .borrow()
            .as_ref()
            .map(lcmd_app::terminal::Terminal::is_dark)
            .expect("terminal")
    };
    assert!(!style.is_dark());
    assert!(terminal_dark(), "opened dark in a light app");
    let shot = |name: &str| {
        if let Some(dir) = std::env::var_os("LCMD_TERMINAL_SCHEME_SCREENSHOT_DIR") {
            let _ = lcmd_app::terminal::Terminal::feed(
                window.imp().terminal.borrow().as_ref().unwrap(),
                "ls --color=always /\n",
            );
            pump(Duration::from_millis(1000));
            assert!(
                std::process::Command::new("import")
                    .args(["-window", "root"])
                    .arg(std::path::Path::new(&dir).join(name))
                    .status()
                    .expect("screenshot requires ImageMagick import")
                    .success()
            );
        }
    };
    for (app, app_name, app_dark) in [
        (adw::ColorScheme::ForceLight, "light", false),
        (adw::ColorScheme::ForceDark, "dark", true),
        (adw::ColorScheme::ForceLight, "light", false),
    ] {
        style.set_color_scheme(app);
        pump(Duration::from_millis(300));
        assert_eq!(style.is_dark(), app_dark);
        for (value, always) in [
            ("follow", None),
            ("dark", Some(true)),
            ("light", Some(false)),
        ] {
            window
                .save_config_setting("terminal.color_scheme", &value)
                .unwrap();
            pump(Duration::from_millis(300));
            assert_eq!(
                terminal_dark(),
                always.unwrap_or(app_dark),
                "{value} in a {app_name} app"
            );
            shot(&format!("terminal-{value}-in-{app_name}-app.png"));
        }
        // Back to following: the app style change is picked up live.
        window
            .save_config_setting("terminal.color_scheme", &"follow")
            .unwrap();
    }
    // Following the app after the style flips.
    style.set_color_scheme(adw::ColorScheme::ForceDark);
    pump(Duration::from_millis(300));
    assert!(terminal_dark());
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn terminal_window_keeps_shell_and_follows_settings() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.terminaltest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::current_dir().unwrap().join(format!(
        "target/terminal-window-test-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let left = directory.join("left");
    let right = directory.join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    let store = lcmd_core::ConfigStore::open(Some(&directory)).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&left), Location::local(&right)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    window.toggle_terminal();
    assert!(window.imp().terminal_slot.is_visible());
    let widget = window
        .imp()
        .terminal
        .borrow()
        .as_ref()
        .unwrap()
        .widget()
        .clone();
    let context = glib::MainContext::default();
    let wait_until = |predicate: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !predicate() && Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(predicate(), "timed out waiting for terminal");
    };
    wait_until(&|| window.imp().terminal_slot.height() > 0);
    assert!(window.terminal_has_focus());
    let initial_height = window.imp().terminal_slot.height();
    window
        .imp()
        .terminal_pane
        .set_position(window.imp().terminal_pane.position().saturating_add(100));
    wait_until(&|| window.imp().terminal_slot.height() != initial_height);
    let height = window.imp().terminal_slot.height().cast_unsigned();
    window.toggle_terminal();
    assert_eq!(window.config_snapshot().terminal.height, height);
    window.toggle_terminal();
    assert_eq!(
        window.imp().terminal.borrow().as_ref().unwrap().widget(),
        &widget
    );
    window.dispatch(Msg::SwitchActiveTo(Side::Right));
    let marker = directory.join("pwd-result");
    let line = window.command_line().unwrap().entry();
    // The shell writes the file before it is back at its prompt; until
    // then the terminal refuses further input.
    let command_finished = || {
        std::fs::metadata(&marker).is_ok_and(|metadata| metadata.len() > 0)
            && window
                .imp()
                .terminal
                .borrow()
                .as_ref()
                .is_some_and(lcmd_app::terminal::Terminal::is_idle)
    };
    line.set_text(&format!("pwd > '{}'", marker.display()));
    line.emit_activate();
    wait_until(&command_finished);
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap().trim(),
        right.to_str().unwrap()
    );
    std::fs::remove_file(&marker).unwrap();
    window
        .save_config_setting("terminal.follow_active_directory", &false)
        .unwrap();
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    line.set_text(&format!("pwd > '{}'", marker.display()));
    line.emit_activate();
    wait_until(&command_finished);
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap().trim(),
        right.to_str().unwrap()
    );
    std::fs::remove_file(&marker).unwrap();
    window
        .save_config_setting("terminal.follow_active_directory", &true)
        .unwrap();
    line.set_text(&format!("pwd > '{}'", marker.display()));
    line.emit_activate();
    wait_until(&command_finished);
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap().trim(),
        left.to_str().unwrap()
    );
    window
        .imp()
        .terminal
        .borrow()
        .as_ref()
        .unwrap()
        .feed("exit\n")
        .unwrap();
    wait_until(&|| {
        window
            .imp()
            .terminal
            .borrow()
            .as_ref()
            .is_some_and(lcmd_app::terminal::Terminal::is_stopped)
    });
    window.toggle_terminal();
    window.toggle_terminal();
    assert_ne!(
        window.imp().terminal.borrow().as_ref().unwrap().widget(),
        &widget
    );
    let previous_height = window.imp().terminal_slot.height();
    window
        .imp()
        .terminal_pane
        .set_position(window.imp().terminal_pane.position().saturating_add(50));
    wait_until(&|| window.imp().terminal_slot.height() != previous_height);
    let close_height = window.imp().terminal_slot.height().cast_unsigned();
    window.close();
    assert_eq!(window.config_snapshot().terminal.height, close_height);
    std::fs::remove_dir_all(directory).unwrap();
}

fn wait_for(what: &str, seconds: u64, predicate: &dyn Fn() -> bool) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while !predicate() && Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(predicate(), "timed out waiting for {what}");
}

/// Scrollback and screen text; works while the terminal is not shown.
fn terminal_text(window: &LcmdWindow) -> String {
    let terminal = window.imp().terminal.borrow();
    terminal
        .as_ref()
        .and_then(lcmd_app::terminal::Terminal::text)
        .unwrap_or_default()
}

/// Whether keyboard focus is in the entry, or in the file list (its rows)
/// of the panel on `side`.
fn entry_has_focus(window: &LcmdWindow, line: &gtk::Entry) -> bool {
    gtk::prelude::GtkWindowExt::focus(window).is_some_and(|focus| focus.is_ancestor(line))
}

fn panel_list_has_focus(window: &LcmdWindow, side: Side) -> bool {
    let panel = window.panel(side);
    let view: gtk::Widget = panel.view().upcast();
    let grid: gtk::Widget = panel.grid().upcast();
    gtk::prelude::GtkWindowExt::focus(window).is_some_and(|focus| {
        focus == view || focus == grid || focus.is_ancestor(&view) || focus.is_ancestor(&grid)
    })
}

/// Real key events through XTEST, then let the main loop settle.
fn press_keys(keys: &[&str]) {
    let status = crate::tests::test_input::command("send_keys")
        .args(keys)
        .status()
        .expect("python3");
    assert!(status.success(), "key injection failed");
    let context = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn activate_trigger(window: &LcmdWindow, trigger: &str) -> bool {
    let expected = gtk::ShortcutTrigger::parse_string(trigger)
        .unwrap()
        .to_string();
    let controller = window.imp().shortcut_controller.borrow().clone().unwrap();
    for index in 0..controller.n_items() {
        let shortcut = controller
            .item(index)
            .and_downcast::<gtk::Shortcut>()
            .unwrap();
        if shortcut
            .trigger()
            .is_some_and(|trigger| trigger.to_string() == expected)
        {
            return shortcut.action().unwrap().activate(
                gtk::ShortcutActionFlags::empty(),
                window,
                None,
            );
        }
    }
    false
}

/// Entry commands run in the hidden shell; `cd` (typed in the entry, in
/// the shell, or by panel navigation) keeps the panel and shell in sync;
/// Ctrl+O shows the earlier output at full size and returns to the panels.
/// Ctrl+Enter and Ctrl+Shift+Enter append names and paths to the command
/// line while focus stays in the panel.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn insert_name_and_path_into_command_line() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.insertnametest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::current_dir()
        .unwrap()
        .join(format!("target/insert-name-test-{}", std::process::id()));
    let left = directory.join("left");
    let right = directory.join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    std::fs::write(left.join("alpha.txt"), "").unwrap();
    std::fs::write(left.join("be ta.txt"), "").unwrap();
    let mut store = lcmd_core::ConfigStore::open(Some(&directory)).unwrap();
    store.set("terminal.shell", "bash").unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&left), Location::local(&right)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1000, 700);
    window.present();
    wait_for("entries", 10, &|| {
        window.panel(Side::Left).entries().len() >= 2
    });
    let select = |name: &str| {
        let selection = window.panel(Side::Left).selection();
        let position = (0..selection.n_items())
            .find(|&index| {
                selection
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .and_then(|item| item.entry())
                    .is_some_and(|entry| entry.name == name)
            })
            .unwrap();
        selection.set_selected(position);
    };
    window.focus_active_panel();
    wait_for("panel focus", 5, &|| {
        panel_list_has_focus(&window, Side::Left)
    });
    let line = window.command_line().unwrap().entry().clone();
    line.set_text("ls");
    select("alpha.txt");
    assert!(activate_trigger(&window, "<Control>Return"));
    select("be ta.txt");
    assert!(activate_trigger(&window, "<Control>Return"));
    assert_eq!(line.text(), "ls alpha.txt 'be ta.txt' ");
    assert!(activate_trigger(&window, "<Control><Shift>Return"));
    assert_eq!(
        line.text(),
        format!(
            "ls alpha.txt 'be ta.txt' '{}' ",
            left.join("be ta.txt").display()
        )
    );
    assert!(window.imp().command_slot.is_visible());
    assert!(panel_list_has_focus(&window, Side::Left));
    window.close();
    std::fs::remove_dir_all(directory).unwrap();
}

/// While a program runs in the shell (here `cat`, then `exec cat`), panel
/// changes type nothing into it, a command from the entry is refused, OSC 7
/// of other hosts (or from a busy shell) does not move the panel, and when
/// the prompt returns the shell changes directory once, to the latest one.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn busy_shell_gets_no_directory_changes() {
    #[cfg(vte_terminal)]
    #[allow(unused_imports)]
    use vte::prelude::*;
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.shellbusytest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::current_dir()
        .unwrap()
        .join(format!("target/shell-busy-test-{}", std::process::id()));
    let left = directory.join("left");
    let first = left.join("first");
    let second = left.join("second");
    let right = directory.join("right");
    for dir in [&first, &second, &right] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let shell = std::env::var("LCMD_TEST_SHELL").unwrap_or_else(|_| "bash".into());
    let mut store = lcmd_core::ConfigStore::open(Some(&directory)).unwrap();
    store.set("terminal.shell", &shell).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&left), Location::local(&right)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1000, 700);
    window.present();
    wait_for("window", 5, &|| window.imp().panels.height() > 0);
    let with_terminal = |action: &dyn Fn(&lcmd_app::terminal::Terminal) -> bool| {
        window.imp().terminal.borrow().as_ref().is_some_and(action)
    };
    let idle = || with_terminal(&lcmd_app::terminal::Terminal::is_idle);
    let shell_cwd = || {
        let pid = window
            .imp()
            .terminal
            .borrow()
            .as_ref()
            .and_then(lcmd_app::terminal::Terminal::shell_pid)?;
        std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
    };
    let line = window.command_line().unwrap().entry().clone();
    let run = |text: &str| {
        line.set_text(text);
        line.emit_activate();
    };
    // Let the panel directory settle for `seconds` while the main loop runs.
    let settle = |seconds: u64| {
        let until = Instant::now() + Duration::from_secs(seconds);
        wait_for("settling", seconds + 2, &|| Instant::now() >= until);
    };

    run("echo lcmd-ready");
    wait_for("first prompt", 15, &|| {
        terminal_text(&window).contains("lcmd-ready") && idle()
    });
    wait_for("shell in left", 5, &|| {
        shell_cwd().as_deref() == Some(&*left)
    });

    // A foreground program that reads stdin stands in for ssh.
    run("cat");
    wait_for("cat to start", 5, &|| !idle());
    window.dispatch(Msg::Navigate(Location::local(&first)));
    window.dispatch(Msg::Navigate(Location::local(&second)));
    settle(2);
    assert!(!idle());
    assert_eq!(shell_cwd().as_deref(), Some(&*left), "shell was moved");
    assert!(!terminal_text(&window).contains("__lcmd_cd"));
    // The command line refuses to type into the running program.
    run("echo typed-into-cat");
    assert_eq!(line.text(), "echo typed-into-cat");
    assert!(
        window
            .command_result()
            .is_some_and(|message| message.to_lowercase().contains("busy")),
        "{:?}",
        window.command_result()
    );
    line.set_text("");
    // Reports from another host, or from a shell that is not at its
    // prompt, do not move the panel.
    let inject = |bytes: &[u8]| {
        window
            .imp()
            .terminal
            .borrow()
            .as_ref()
            .unwrap()
            .inject_output(bytes);
    };
    let send_raw = |bytes: &[u8]| {
        window
            .imp()
            .terminal
            .borrow()
            .as_ref()
            .unwrap()
            .send_raw(bytes);
    };
    let host = glib::host_name();
    // The shell integration reports the directory in OSC 7 (VTE) or in a
    // window title (the built-in terminal); other hosts' reports are
    // injected the same way.
    let report = |host: &str, dir: &std::path::Path| {
        let uri = format!("file://{host}{}", dir.display());
        #[cfg(vte_terminal)]
        if lcmd_app::term::kind() == lcmd_app::term::Kind::Vte {
            inject(format!("\x1b]7;{uri}\x07").as_bytes());
            return;
        }
        inject(format!("\x1b]2;lcmd:{uri}\x07").as_bytes());
    };
    report("some-remote-host.invalid", &right);
    report(&host, &right);
    settle(1);
    assert_eq!(window.location(Side::Left), Location::local(&second));

    // End cat: the shell goes to the latest directory, once, never via the first.
    let seen = Rc::new(RefCell::new(Vec::<PathBuf>::new()));
    send_raw(b"\x04");
    wait_for("shell to follow", 10, &|| {
        let cwd = shell_cwd();
        if let Some(cwd) = cwd.clone()
            && seen.borrow().last() != Some(&cwd)
        {
            seen.borrow_mut().push(cwd);
        }
        cwd.as_deref() == Some(&*second)
    });
    settle(1);
    assert_eq!(seen.borrow().as_slice(), [left.clone(), second.clone()]);
    assert!(!terminal_text(&window).contains("typed-into-cat"));
    assert!(idle());
    // At the prompt, a report of another host is still ignored.
    report("some-remote-host.invalid", &right);
    settle(1);
    assert_eq!(window.location(Side::Left), Location::local(&second));
    assert_eq!(shell_cwd().as_deref(), Some(&*second));

    // `exec` keeps the shell's pid and process group; the integration
    // reports the running command.
    run("exec cat");
    wait_for("exec cat", 5, &|| !idle());
    window.dispatch(Msg::Navigate(Location::local(&first)));
    settle(2);
    assert_eq!(
        shell_cwd().as_deref(),
        Some(&*second),
        "exec'd program moved"
    );
    assert!(!terminal_text(&window).contains("__lcmd_cd"));
    // The program exits, taking the shell with it: nothing is pending.
    send_raw(b"\x04");
    wait_for("shell exit", 10, &|| {
        with_terminal(&lcmd_app::terminal::Terminal::is_stopped)
    });
    window.close();
    std::fs::remove_dir_all(directory).unwrap();
}

/// The shell is `$LCMD_TEST_SHELL` (default `bash`), with integration.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn command_line_shell_and_panels_stay_in_sync() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.shellsynctest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::current_dir()
        .unwrap()
        .join(format!("target/shell-sync-test-{}", std::process::id()));
    let left = directory.join("left");
    let right = directory.join("right");
    let spaced = left.join("sub 'dir'");
    std::fs::create_dir_all(&spaced).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    std::fs::write(left.join("listed-by-ls.txt"), "").unwrap();
    let shell = std::env::var("LCMD_TEST_SHELL").unwrap_or_else(|_| "bash".into());
    let mut store = lcmd_core::ConfigStore::open(Some(&directory)).unwrap();
    store.set("terminal.shell", &shell).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&left), Location::local(&right)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1000, 700);
    window.present();
    wait_for("window", 5, &|| window.imp().panels.height() > 0);
    let marker = directory.join("pwd-result");
    let shell_pwd = |line: &gtk::Entry| {
        let _ = std::fs::remove_file(&marker);
        line.set_text(&format!("pwd > '{}'", marker.display()));
        line.emit_activate();
        wait_for("pwd", 15, &|| {
            std::fs::read_to_string(&marker).is_ok_and(|text| text.ends_with('\n'))
        });
        PathBuf::from(std::fs::read_to_string(&marker).unwrap().trim_end())
    };

    // Ctrl+E shows and focuses the hidden command line.
    assert!(!window.imp().command_slot.is_visible());
    assert!(activate_trigger(&window, "<Control>e"));
    assert!(window.imp().command_slot.is_visible());
    assert!(window.config_snapshot().appearance.show_command_line);
    let line = window.command_line().unwrap().entry().clone();
    // No path label sits before the entry; the working directory is in
    // its tooltip and follows the active panel.
    assert!(line.prev_sibling().is_none(), "no label before the entry");
    assert_eq!(
        line.tooltip_text().as_deref(),
        Some(format!("Runs in {}", left.display()).as_str())
    );
    wait_for("entry focus", 5, &|| {
        gtk::prelude::GtkWindowExt::focus(&window).is_some_and(|focus| focus.is_ancestor(&line))
    });

    // Escape returns to the panel and keeps the text and cursor; Ctrl+E
    // comes back to them.
    line.set_text("keep me");
    line.set_position(4);
    press_keys(&["Escape"]);
    wait_for("panel focus after Escape", 5, &|| {
        panel_list_has_focus(&window, Side::Left)
    });
    assert_eq!(line.text(), "keep me");
    press_keys(&["Control_L+e"]);
    wait_for("entry focus after Ctrl+E", 5, &|| {
        entry_has_focus(&window, &line)
    });
    assert_eq!(line.text(), "keep me");
    assert_eq!(line.position(), 4);
    assert_eq!(line.selection_bounds(), None);
    line.set_text("");

    // Empty input does nothing: focus stays in the entry.
    line.set_text("  ");
    line.emit_activate();
    assert!(entry_has_focus(&window, &line));

    // A command from the entry runs without showing the shell. It is
    // queued while the shell starts; focus returns to the active panel's
    // list by default.
    line.set_text("printf 'lcmd-%s\\n' first-output; ls");
    line.emit_activate();
    assert_eq!(line.text(), "");
    wait_for("panel focus after a command", 5, &|| {
        panel_list_has_focus(&window, Side::Left)
    });
    wait_for("ls output", 15, &|| {
        terminal_text(&window).contains("lcmd-first-output")
    });
    wait_for("ls output", 5, &|| {
        terminal_text(&window).contains("listed-by-ls.txt")
    });
    assert!(!window.imp().terminal_slot.is_visible());
    assert!(!window.shell_fullscreen());
    assert!(window.imp().panels.is_visible());

    // `cd` in the entry navigates the active panel; the shell follows.
    window.focus_command_line();
    wait_for("entry focus", 5, &|| entry_has_focus(&window, &line));
    line.set_text("cd \"sub 'dir'\"");
    line.emit_activate();
    assert_eq!(window.location(Side::Left), Location::local(&spaced));
    assert_eq!(
        line.tooltip_text().as_deref(),
        Some(format!("Runs in {}", spaced.display()).as_str())
    );
    wait_for("panel focus after cd", 5, &|| {
        panel_list_has_focus(&window, Side::Left)
    });
    assert_eq!(shell_pwd(&line), spaced);
    line.set_text("cd ..");
    line.emit_activate();
    assert_eq!(window.location(Side::Left), Location::local(&left));
    line.set_text("cd -");
    line.emit_activate();
    assert_eq!(window.location(Side::Left), Location::local(&spaced));
    // An invalid directory is reported, changes nothing and keeps focus
    // in the entry for correction.
    window.focus_command_line();
    wait_for("entry focus", 5, &|| entry_has_focus(&window, &line));
    line.set_text("cd missing-directory");
    line.emit_activate();
    assert_eq!(line.text(), "cd missing-directory");
    assert!(entry_has_focus(&window, &line));
    assert!(
        window
            .command_result()
            .is_some_and(|message| message.contains("No such folder")),
        "{:?}",
        window.command_result()
    );
    assert_eq!(window.location(Side::Left), Location::local(&spaced));

    // Keep mode applies live: focus stays in the entry after a command,
    // a `cd` and a failed `cd`.
    window
        .save_config_setting("terminal.keep_command_line_focus", &true)
        .unwrap();
    line.set_text("printf 'lcmd-%s\\n' kept-focus");
    line.emit_activate();
    assert_eq!(line.text(), "");
    wait_for("kept output", 15, &|| {
        terminal_text(&window).contains("lcmd-kept-focus")
    });
    assert!(entry_has_focus(&window, &line));
    line.set_text("cd ..");
    line.emit_activate();
    assert_eq!(window.location(Side::Left), Location::local(&left));
    assert!(entry_has_focus(&window, &line));
    line.set_text("cd missing-directory");
    line.emit_activate();
    assert_eq!(line.text(), "cd missing-directory");
    assert!(entry_has_focus(&window, &line));
    line.set_text("cd -");
    line.emit_activate();
    assert_eq!(window.location(Side::Left), Location::local(&spaced));
    assert!(entry_has_focus(&window, &line));
    window
        .save_config_setting("terminal.keep_command_line_focus", &false)
        .unwrap();
    // Switching back to the default applies to the next command too.
    line.set_text("true");
    line.emit_activate();
    wait_for("panel focus after switching back", 5, &|| {
        panel_list_has_focus(&window, Side::Left)
    });

    // Panel navigation and switching panels move the shell.
    window.dispatch(Msg::GoParent);
    assert_eq!(shell_pwd(&line), left);
    window.dispatch(Msg::SwitchActiveTo(Side::Right));
    assert_eq!(shell_pwd(&line), right);
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    assert_eq!(shell_pwd(&line), left);
    // A panel change while a command runs waits for the prompt.
    line.set_text("sleep 1");
    line.emit_activate();
    window.dispatch(Msg::Navigate(Location::local(&right)));
    let started = Instant::now();
    // The command line does not type into a running program: wait for it.
    let shell_idle = || {
        window
            .imp()
            .terminal
            .borrow()
            .as_ref()
            .is_some_and(lcmd_app::terminal::Terminal::is_idle)
    };
    wait_for("sleep to start", 5, &|| !shell_idle());
    wait_for("sleep to end", 10, &shell_idle);
    assert_eq!(shell_pwd(&line), right);
    assert_eq!(
        line.tooltip_text().as_deref(),
        Some(format!("Runs in {}", right.display()).as_str())
    );
    assert!(started.elapsed() >= Duration::from_millis(500));

    // A `cd` the shell runs itself (compound command) moves the panel.
    line.set_text(&format!(
        "true && cd {} && echo lcmd-moved",
        lcmd_app::shell_integration::quote(
            spaced.to_str().unwrap(),
            lcmd_app::shell_integration::ShellKind::detect(&shell)
        )
    ));
    line.emit_activate();
    wait_for("panel following the shell", 15, &|| {
        window.location(Side::Left) == Location::local(&spaced)
    });

    // Ctrl+O: full-size shell with earlier output; the header stays.
    let panels_height = window.imp().panels.height();
    window.focus_active_panel();
    assert!(activate_trigger(&window, "<Control>o"));
    assert!(window.shell_fullscreen());
    wait_for("full-size shell", 5, &|| {
        window.imp().terminal_slot.height() > panels_height
    });
    assert!(!window.imp().panels.is_visible());
    assert!(!window.imp().command_slot.is_visible());
    assert!(!window.imp().button_slot.is_visible());
    assert!(window.imp().main_menu_button.is_mapped());
    wait_for("terminal focus", 5, &|| window.terminal_has_focus());
    let text = terminal_text(&window);
    assert!(text.contains("lcmd-first-output"), "{text}");
    assert!(text.contains("lcmd-moved"), "{text}");
    assert!(!text.contains("Welcome to fish"), "{text}");
    // Ctrl+O is caught while the terminal has focus.
    assert!(activate_trigger(&window, "<Control>o"));
    assert!(!window.shell_fullscreen());
    assert!(window.imp().panels.is_visible());
    assert!(window.imp().command_slot.is_visible());
    assert!(!window.imp().terminal_slot.is_visible());
    wait_for("panel focus", 5, &|| {
        gtk::prelude::GtkWindowExt::focus(&window)
            .is_some_and(|focus| focus.is_ancestor(window.panel(Side::Left)))
    });
    // The split terminal survives a full-size round trip.
    window.toggle_terminal();
    assert!(window.imp().terminal_slot.is_visible());
    window.toggle_shell();
    window.toggle_shell();
    assert!(window.imp().terminal_slot.is_visible());
    assert!(window.imp().panels.is_visible());
    window.close();
    std::fs::remove_dir_all(directory).unwrap();
}

/// Quit is not left to the shell: its key works with the terminal focused,
/// while the other shortcuts stay with the shell.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_quit_key_works_in_the_terminal() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.quit-terminal")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(gio::Cancellable::NONE).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-quit-term-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let store = lcmd_core::ConfigStore::open(Some(&directory)).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&directory), Location::local(&directory)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    window.toggle_terminal();
    wait_for("terminal focus", 5, &|| window.terminal_has_focus());
    assert!(!activate_trigger(&window, "<Control>t"));
    assert!(activate_trigger(&window, "<Control><Shift>q"));
    std::fs::remove_dir_all(directory).unwrap();
}

/// `terminal.command_line_output` decides whether the terminal is shown
/// when a command from the command line ends; it applies live. The shell
/// is `$LCMD_TEST_SHELL` (default `bash`), with integration.
#[test]
#[allow(clippy::too_many_lines)]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn command_line_output_shows_the_terminal_as_configured() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.cmdlineoutputtest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::current_dir()
        .unwrap()
        .join(format!("target/cmdline-output-test-{}", std::process::id()));
    let left = directory.join("left");
    let right = directory.join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    let shell = std::env::var("LCMD_TEST_SHELL").unwrap_or_else(|_| "bash".into());
    let mut store = lcmd_core::ConfigStore::open(Some(&directory)).unwrap();
    store.set("terminal.shell", &shell).unwrap();
    let config = store.config().clone();
    assert_eq!(
        config.terminal.command_line_output,
        lcmd_core::CommandLineOutput::OnError
    );
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&left), Location::local(&right)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1000, 700);
    window.present();
    wait_for("window", 5, &|| window.imp().panels.height() > 0);
    assert!(activate_trigger(&window, "<Control>e"));
    let line = window.command_line().unwrap().entry().clone();
    wait_for("entry focus", 5, &|| entry_has_focus(&window, &line));
    // Runs `command` and waits until the shell is at its prompt again plus a moment for the
    // end report to be handled.
    let run = |command: &str| {
        window.focus_command_line();
        line.set_text(command);
        line.emit_activate();
        assert_eq!(line.text(), "");
        wait_for("command start", 15, &|| {
            window.imp().terminal.borrow().is_some()
        });
        let idle = || {
            window
                .imp()
                .terminal
                .borrow()
                .as_ref()
                .is_some_and(lcmd_app::terminal::Terminal::is_idle)
        };
        std::thread::sleep(Duration::from_millis(200));
        wait_for("shell idle", 15, &idle);
        let until = Instant::now() + Duration::from_millis(500);
        while Instant::now() < until {
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let hide = || {
        if window.imp().terminal_slot.is_visible() {
            window.toggle_terminal();
        }
        assert!(!window.imp().terminal_slot.is_visible());
    };
    let set = |value: &str| {
        window
            .save_config_setting("terminal.command_line_output", &value)
            .unwrap();
    };

    // Default (on error): success keeps the terminal hidden, failure
    // shows it without taking the focus from the panel.
    run("true");
    assert!(!window.imp().terminal_slot.is_visible());
    run("false");
    wait_for("terminal after a failure", 5, &|| {
        window.imp().terminal_slot.is_visible()
    });
    assert!(!window.terminal_has_focus());
    assert!(panel_list_has_focus(&window, Side::Left));
    hide();
    // The same failure again: reports that repeat are still seen.
    run("false");
    wait_for("terminal after a repeated failure", 5, &|| {
        window.imp().terminal_slot.is_visible()
    });
    hide();
    run("sh -c 'exit 3'");
    wait_for("terminal after exit 3", 5, &|| {
        window.imp().terminal_slot.is_visible()
    });
    hide();

    // Always: also after a success; applied without restarting.
    set("always");
    run("true");
    wait_for("terminal after success", 5, &|| {
        window.imp().terminal_slot.is_visible()
    });
    hide();

    // Never: not even after a failure.
    set("never");
    run("false");
    assert!(!window.imp().terminal_slot.is_visible());

    // Back to on_error, live.
    set("on_error");
    run("true");
    assert!(!window.imp().terminal_slot.is_visible());
    run("false");
    wait_for("terminal after a failure again", 5, &|| {
        window.imp().terminal_slot.is_visible()
    });
    // A command typed in the terminal itself does not count.
    hide();
    run("true");
    assert!(!window.imp().terminal_slot.is_visible());
    window.close();
    std::fs::remove_dir_all(directory).unwrap();
}
