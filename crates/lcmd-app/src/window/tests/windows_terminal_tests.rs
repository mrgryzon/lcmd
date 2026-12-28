use super::*;
use std::time::Instant;

fn wait_for(what: &str, seconds: u64, predicate: &dyn Fn() -> bool, detail: &dyn Fn() -> String) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while !predicate() && Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(predicate(), "timed out waiting for {what}: {}", detail());
}

fn terminal_text(window: &LcmdWindow) -> String {
    window
        .imp()
        .terminal
        .borrow()
        .as_ref()
        .and_then(lcmd_app::terminal::Terminal::text)
        .unwrap_or_default()
}

/// The last component of a path, lower case: the temporary directory may
/// be reported by its short (8.3) name.
fn leaf(path: &str) -> String {
    path.trim()
        .trim_end_matches('\\')
        .rsplit('\\')
        .next()
        .unwrap_or_default()
        .to_lowercase()
}

/// Runs the scenario with `shell` (`None`: the default, PowerShell when
/// installed). `pwd_command` writes the shell's directory into `marker`;
/// `echo_command` prints "lcmd-" and 42 without that text in the command.
#[allow(clippy::too_many_lines)]
fn scenario(
    id: &str,
    shell: Option<&str>,
    pwd_command: &dyn Fn(&str) -> String,
    echo: (&str, &str),
) {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let application = adw::Application::builder()
        .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
    let left = directory.join("left dir");
    let right = directory.join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    std::fs::create_dir_all(directory.join("config")).unwrap();
    let store = lcmd_core::ConfigStore::open(Some(&directory.join("config"))).unwrap();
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
    if let Some(shell) = shell {
        window
            .save_config_setting("terminal.shell", &shell)
            .unwrap();
    }
    window.present();
    let must = |what: &str, seconds: u64, predicate: &dyn Fn() -> bool| {
        wait_for(what, seconds, predicate, &|| terminal_text(&window));
    };
    window.toggle_terminal();
    assert!(window.imp().terminal_slot.is_visible());
    must("the prompt", 30, &|| terminal_text(&window).contains('>'));

    // Typing: the command goes through the entry into the shell.
    let line = window.command_line().unwrap().entry();
    let idle = || {
        window
            .imp()
            .terminal
            .borrow()
            .as_ref()
            .is_some_and(lcmd_app::terminal::Terminal::is_idle)
    };
    must("idle shell", 30, &idle);
    line.set_text(echo.0);
    line.emit_activate();
    must("echo output", 30, &|| {
        terminal_text(&window).contains(echo.1)
    });

    // A running command keeps the shell busy: panel changes wait for it,
    // and Ctrl+C ends it.
    must("idle shell", 30, &idle);
    line.set_text("ping -t 127.0.0.1");
    line.emit_activate();
    must("ping output", 30, &|| {
        terminal_text(&window).contains("Reply from")
    });
    assert!(
        !idle(),
        "the shell is busy while ping runs: {}",
        terminal_text(&window)
    );
    window.dispatch(Msg::SwitchActiveTo(Side::Right));
    let until = Instant::now() + Duration::from_millis(1500);
    must("a quiet moment", 5, &|| Instant::now() > until);
    let text = terminal_text(&window);
    assert!(
        !text.contains("Set-Location") && !text.contains("cd /d") && !text.contains("__lcmd_cd"),
        "no directory change while busy: {text}"
    );
    window
        .imp()
        .terminal
        .borrow()
        .as_ref()
        .unwrap()
        .send_raw(b"\x03");
    must("the interrupted command to finish", 30, &idle);

    // Following the active panel, and the directory the shell reports.
    let marker = directory.join("pwd-result");
    let marker_text = marker.to_string_lossy().into_owned();
    let finished = || std::fs::metadata(&marker).is_ok_and(|metadata| metadata.len() > 0) && idle();
    window.dispatch(Msg::SwitchActiveTo(Side::Right));
    must("idle shell", 30, &idle);
    line.set_text(&pwd_command(&marker_text));
    line.emit_activate();
    must("pwd result", 30, &finished);
    let reported = String::from_utf8_lossy(&std::fs::read(&marker).unwrap()).into_owned();
    let reported = reported.trim_start_matches('\u{feff}').to_owned();
    assert_eq!(leaf(&reported), "right", "{reported:?}");
    std::fs::remove_file(&marker).unwrap();

    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    must("idle shell", 30, &idle);
    line.set_text(&pwd_command(&marker_text));
    line.emit_activate();
    must("pwd result", 30, &finished);
    let reported = String::from_utf8_lossy(&std::fs::read(&marker).unwrap()).into_owned();
    assert_eq!(
        leaf(reported.trim_start_matches('\u{feff}')),
        "left dir",
        "{reported:?}"
    );

    // Exit stops the shell; showing the panel again starts a new one.
    let widget = window
        .imp()
        .terminal
        .borrow()
        .as_ref()
        .unwrap()
        .widget()
        .clone();
    window
        .imp()
        .terminal
        .borrow()
        .as_ref()
        .unwrap()
        .feed("exit\n")
        .unwrap();
    must("stopped shell", 30, &|| {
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
    window.close();
    // The restarted shell may still hold the directory as its own.
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn powershell_terminal_types_follows_and_restarts() {
    scenario(
        "winterm-ps",
        None,
        &|marker| format!("(Get-Location).Path | Out-File -Encoding ascii -LiteralPath '{marker}'"),
        ("Write-Output ('lcmd-' + (6*7))", "lcmd-42"),
    );
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn cmd_terminal_types_follows_and_restarts() {
    scenario(
        "winterm-cmd",
        Some("cmd.exe"),
        &|marker| format!("cd > \"{marker}\""),
        ("echo lcmd-%OS%", "lcmd-Windows_NT"),
    );
}

/// Before a drive is ejected the shell leaves it: the folder it was started
/// in and the one it was sent to. cmd's process works in its folder, which
/// can be removed once the shell left; `PowerShell`'s process was moved away
/// at the start, so its folder can be renamed all along.
fn leave_scenario(id: &str, shell: Option<&str>) {
    use lcmd_app::terminal::Leave;
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let application = adw::Application::builder()
        .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
    let drive = directory.join("drive");
    let inner = drive.join("inner");
    let away = directory.join("away");
    for folder in [&inner, &away, &directory.join("config")] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let store = lcmd_core::ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&drive), Location::local(&away)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    if let Some(shell) = shell {
        window
            .save_config_setting("terminal.shell", &shell)
            .unwrap();
    }
    window.present();
    let must = |what: &str, seconds: u64, predicate: &dyn Fn() -> bool| {
        wait_for(what, seconds, predicate, &|| terminal_text(&window));
    };
    window.toggle_terminal();
    let terminal = || window.imp().terminal.borrow();
    let idle = || {
        terminal()
            .as_ref()
            .is_some_and(lcmd_app::terminal::Terminal::is_idle)
    };
    must("the prompt", 30, &|| terminal_text(&window).contains('>'));
    must("idle shell", 30, &idle);
    let is_drive = |folder: &std::path::Path| leaf(&folder.to_string_lossy()) == "drive";
    let held = |folder: &std::path::Path| folder.ancestors().any(is_drive);
    let leave = || terminal().as_ref().unwrap().leave_folders(&held, &away);
    let left = || !terminal().as_ref().unwrap().is_leaving();

    // Busy: nothing is sent.
    let line = window.command_line().unwrap().entry();
    line.set_text("ping -t 127.0.0.1");
    line.emit_activate();
    must("ping output", 30, &|| {
        terminal_text(&window).contains("Reply from")
    });
    assert_eq!(leave(), Leave::Busy);
    terminal().as_ref().unwrap().send_raw(b"\x03");
    must("the interrupted command to finish", 30, &idle);
    assert!(std::fs::remove_dir(&inner).is_ok());
    if shell == Some("cmd.exe") {
        assert!(
            std::fs::remove_dir(&drive).is_err(),
            "the shell works in its folder"
        );
    } else {
        let renamed = directory.join("renamed");
        std::fs::rename(&drive, &renamed)
            .unwrap_or_else(|error| panic!("PowerShell holds its folder: {error}"));
        std::fs::rename(&renamed, &drive).unwrap();
    }

    assert_eq!(
        leave(),
        Leave::Sent(away.clone()),
        "{}",
        terminal_text(&window)
    );
    must("the shell to leave", 30, &left);
    std::fs::remove_dir(&drive)
        .unwrap_or_else(|error| panic!("still in use: {error}: {}", terminal_text(&window)));
    // Once away there is nothing to leave.
    assert_eq!(leave(), Leave::NotThere);
    window.close();
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn powershell_leaves_a_folder_before_it_goes_away() {
    leave_scenario("winleave-ps", None);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn cmd_leaves_a_folder_before_it_goes_away() {
    leave_scenario("winleave-cmd", Some("cmd.exe"));
}

/// `PowerShell` started on the drive and since moved elsewhere does not hold
/// the drive any more: nothing is sent to it, and it still follows the panels.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn powershell_moved_elsewhere_does_not_hold_its_first_folder() {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.winleave-kept")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-winleave-kept-{}", std::process::id()));
    let drive = directory.join("drive");
    let other = directory.join("other");
    let away = directory.join("away");
    for folder in [&drive, &other, &away, &directory.join("config")] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let store = lcmd_core::ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&drive), Location::local(&away)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    let must = |what: &str, seconds: u64, predicate: &dyn Fn() -> bool| {
        wait_for(what, seconds, predicate, &|| terminal_text(&window));
    };
    window.toggle_terminal();
    let idle = || {
        window
            .imp()
            .terminal
            .borrow()
            .as_ref()
            .is_some_and(lcmd_app::terminal::Terminal::is_idle)
    };
    must("the prompt", 30, &|| terminal_text(&window).contains('>'));
    must("idle shell", 30, &idle);

    // The user leaves the drive by hand.
    let line = window.command_line().unwrap().entry();
    line.set_text(&format!(
        "Set-Location -LiteralPath '{}'",
        other.to_string_lossy()
    ));
    line.emit_activate();
    must("the panel to follow the shell", 30, &|| {
        leaf(&window.location(Side::Left).to_string()) == "other" && idle()
    });

    let is_drive = |folder: &std::path::Path| leaf(&folder.to_string_lossy()) == "drive";
    let held = |folder: &std::path::Path| folder.ancestors().any(is_drive);
    assert_eq!(
        window.leave_terminal_dir(&held, &away),
        crate::places::drives::TerminalLeave::NotThere
    );
    std::fs::remove_dir(&drive)
        .unwrap_or_else(|error| panic!("still in use: {error}: {}", terminal_text(&window)));

    // The shell still follows the panels.
    window.dispatch(Msg::SwitchActiveTo(Side::Right));
    let marker = directory.join("pwd-result");
    must("idle shell", 30, &idle);
    line.set_text(&format!(
        "(Get-Location).Path | Out-File -Encoding ascii -LiteralPath '{}'",
        marker.to_string_lossy()
    ));
    line.emit_activate();
    must("pwd result", 30, &|| {
        std::fs::metadata(&marker).is_ok_and(|metadata| metadata.len() > 0) && idle()
    });
    let reported = String::from_utf8_lossy(&std::fs::read(&marker).unwrap()).into_owned();
    assert_eq!(
        leaf(reported.trim_start_matches('\u{feff}')),
        "away",
        "{reported:?}: {}",
        terminal_text(&window)
    );
    window.close();
    let _ = std::fs::remove_dir_all(directory);
}
