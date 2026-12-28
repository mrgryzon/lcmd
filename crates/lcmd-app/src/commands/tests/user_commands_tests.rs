//! GUI tests of user commands that run a program: a command added on the
//! Preferences page runs on the marked files from a shortcut and from the
//! toolbar; asked values, the confirmation and the output window; the list
//! editor. The programs are `sh` scripts (PowerShell scripts on Windows) that
//! write their arguments to a file in the test folder. Each test is ignored and runs in its own process
//! on an isolated X11 display; keys are real XTEST events.

use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::{Msg, Side, UserCommandConfig};
use libadwaita::prelude::*;

use super::dynamic_commands_tests::Harness;
use crate::tests::test_program;
use crate::window::LcmdWindow;

/// Light and dark screenshots of the display (with `LCMD_SHOT_DIR`).
fn shots(name: &str) {
    if std::env::var_os("LCMD_SHOT_DIR").is_none() {
        return;
    }
    let style = libadwaita::StyleManager::default();
    crate::places::gui_tests::places_tests::screenshot(&format!("{name}-light"));
    style.set_color_scheme(libadwaita::ColorScheme::ForceDark);
    crate::places::gui_tests::places_tests::screenshot(&format!("{name}-dark"));
    style.set_color_scheme(libadwaita::ColorScheme::Default);
}

fn descendants(root: &gtk::Widget) -> Vec<gtk::Widget> {
    fn walk(widget: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
        out.push(widget.clone());
        let mut child = widget.first_child();
        while let Some(next) = child {
            child = next.next_sibling();
            walk(&next, out);
        }
    }
    let mut all = Vec::new();
    walk(root, &mut all);
    all
}

fn named<T: IsA<gtk::Widget>>(root: &gtk::Widget, name: &str) -> T {
    descendants(root)
        .into_iter()
        .find(|widget| widget.widget_name() == name)
        .and_then(|widget| widget.downcast::<T>().ok())
        .unwrap_or_else(|| panic!("no widget named {name}"))
}

fn has(root: &gtk::Widget, name: &str) -> bool {
    descendants(root)
        .iter()
        .any(|widget| widget.widget_name() == name)
}

/// The dialog that shows `part`.
fn dialog_with(harness: &Harness, part: &str) -> libadwaita::Dialog {
    harness.wait(part, &|| {
        harness
            .window
            .visible_dialog()
            .is_some_and(|dialog| has(dialog.upcast_ref(), part))
    });
    harness.window.visible_dialog().unwrap()
}

/// Answers the question that is open.
fn answer(harness: &Harness, response: &str) {
    harness.wait("a question", &|| {
        harness
            .window
            .visible_dialog()
            .is_some_and(|dialog| dialog.is::<crate::dialogs::question_dialog::QuestionDialog>())
    });
    harness
        .window
        .visible_dialog()
        .and_downcast::<crate::dialogs::question_dialog::QuestionDialog>()
        .unwrap()
        .respond(response);
    Harness::pump(Duration::from_millis(300));
}

fn cursor_on(window: &LcmdWindow, name: &str) {
    let selection = window.panel(Side::Left).selection();
    let index = (0..selection.n_items())
        .find(|&index| {
            selection
                .item(index)
                .and_downcast::<crate::panel::EntryObject>()
                .is_some_and(|row| row.name() == name)
        })
        .unwrap_or_else(|| panic!("no row {name}"));
    selection.set_selected(index);
    Harness::pump(Duration::from_millis(200));
}

fn mark(window: &LcmdWindow, names: &[&str]) {
    for entry in window.panel(Side::Left).entries() {
        if names.contains(&entry.name.to_string_lossy().as_ref()) {
            window.dispatch(Msg::ToggleMarkEntry(entry.key()));
        }
    }
    Harness::pump(Duration::from_millis(200));
}

fn run_command(window: &LcmdWindow, id: &str) {
    gio::prelude::ActionGroupExt::activate_action(
        window,
        "run-user-command",
        Some(&id.to_variant()),
    );
}

fn user_ids() -> Vec<String> {
    lcmd_app::dynamic_commands::all()
        .into_iter()
        .map(|command| command.id)
        .filter(|id| id.starts_with("user."))
        .collect()
}

/// A command that writes its arguments, one per line, to `file` in its folder.
fn writer(harness: &Harness, id: &str, file: &str, arguments: &[&str]) -> UserCommandConfig {
    writer_in(&harness.directory, id, file, arguments)
}

fn writer_in(
    directory: &std::path::Path,
    id: &str,
    file: &str,
    arguments: &[&str],
) -> UserCommandConfig {
    let (program, mut all) = test_program::write_arguments(directory, file);
    all.extend(arguments.iter().map(|a| (*a).to_owned()));
    UserCommandConfig {
        id: id.to_owned(),
        title: id.to_owned(),
        program,
        arguments: all,
        ..UserCommandConfig::default()
    }
}

fn read_when_written(harness: &Harness, file: &str, step: &str) -> String {
    let path = harness.directory.join("work").join(file);
    harness.wait(&format!("{file} after {step}"), &|| {
        std::fs::read_to_string(&path).is_ok_and(|text| !text.is_empty())
    });
    std::fs::read_to_string(&path).unwrap()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn a_command_added_in_preferences_runs_on_marked_files_from_a_shortcut_and_the_toolbar() {
    let harness = Harness::new("user-command-run");
    let window = &harness.window;
    mark(window, &["alpha.txt", "gamma.txt"]);

    // Preferences > User commands > Add command.
    let (close, root) = crate::settings::test_open_page(window, "user-commands");
    named::<gtk::Button>(&root, "user-commands-add").emit_clicked();
    let dialog = dialog_with(&harness, "user-command-form");
    let form: gtk::Widget = dialog.clone().upcast();
    let save: gtk::Button = named(&form, "user-command-save");
    // Nothing to run yet: Save waits for a program.
    assert!(!save.is_sensitive());
    named::<libadwaita::EntryRow>(&form, "user-command-title").set_text("Write args");
    // The id follows the title.
    assert_eq!(
        named::<libadwaita::EntryRow>(&form, "user-command-id").text(),
        "write-args"
    );
    let (program, mut arguments) =
        test_program::write_arguments(&harness.directory, "argv-out.txt");
    arguments.push("{marked_names}".to_owned());
    named::<libadwaita::EntryRow>(&form, "user-command-program").set_text(&program);
    named::<gtk::TextView>(&form, "user-command-arguments")
        .buffer()
        .set_text(&arguments.join("\n"));
    Harness::pump(Duration::from_millis(200));
    assert!(save.is_sensitive());
    shots("user-command-form");
    save.emit_clicked();
    Harness::pump(Duration::from_millis(300));
    close();

    let saved = window.config_snapshot().user_commands;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].id, "write-args");
    assert_eq!(saved[0].arguments, arguments);
    assert!(
        crate::tests::test_input::config_files_text(&harness.directory.join("config"))
            .contains("[[user_commands]]")
    );
    assert_eq!(user_ids(), ["user.write-args"]);
    assert_eq!(
        lcmd_app::command_surfaces::registry()
            .get("user.write-args")
            .unwrap()
            .title,
        "Write args"
    );

    // A shortcut and a toolbar button, as the editors would save them.
    let mut toolbar = window.config_snapshot().toolbar;
    toolbar.push("user.write-args".to_owned());
    window.save_config_setting("toolbar", &toolbar).unwrap();
    window
        .save_config_setting(
            "keymap.bindings",
            &std::collections::BTreeMap::from([(
                "user.write-args".to_owned(),
                vec!["<Control><Alt>k".to_owned()],
            )]),
        )
        .unwrap();
    let out = harness.directory.join("work/argv-out.txt");
    harness.press(&["Control_L+Alt_L+k"]);
    assert_eq!(
        read_when_written(&harness, "argv-out.txt", "the shortcut"),
        "alpha.txt\ngamma.txt\n"
    );

    // The toolbar button runs it again.
    std::fs::remove_file(&out).unwrap();
    let button = {
        let slot = window.toolbar_slot().child().unwrap();
        descendants(&slot)
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
            .find(|button| {
                button
                    .action_target_value()
                    .and_then(|target| target.str().map(str::to_owned))
                    .as_deref()
                    == Some("user.write-args")
            })
            .expect("a toolbar button")
    };
    button.emit_clicked();
    assert_eq!(
        read_when_written(&harness, "argv-out.txt", "the toolbar"),
        "alpha.txt\ngamma.txt\n"
    );

    // Without marks the file under the cursor is used.
    mark(window, &["alpha.txt", "gamma.txt"]);
    cursor_on(window, "beta.txt");
    std::fs::remove_file(&out).unwrap();
    run_command(window, "user.write-args");
    assert_eq!(
        read_when_written(&harness, "argv-out.txt", "no marks"),
        "beta.txt\n"
    );
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn asked_values_the_confirmation_and_the_output_window() {
    let harness = Harness::new("user-command-ask");
    let window = &harness.window;
    let (program, mut arguments) = test_program::script(
        &harness.directory,
        "echo",
        "printf 'out:%s\\n' \"$1\"; printf 'err\\n' >&2; exit 3",
        "[Console]::Out.WriteLine('out:' + $args[0]); [Console]::Error.WriteLine('err'); exit 3",
    );
    arguments.push("{ask:Say what}".to_owned());
    let echo = UserCommandConfig {
        id: "echo".to_owned(),
        title: "Echo".to_owned(),
        program,
        arguments,
        show_output: true,
        confirm: true,
        ..UserCommandConfig::default()
    };
    let (program, arguments) = test_program::script(
        &harness.directory,
        "touch",
        "echo done > ran.txt",
        "Set-Content ran.txt done",
    );
    let touch = UserCommandConfig {
        id: "touch".to_owned(),
        program,
        arguments,
        confirm: true,
        ..UserCommandConfig::default()
    };
    let missing = UserCommandConfig {
        id: "missing".to_owned(),
        program: "lcmd-no-such-program".to_owned(),
        ..UserCommandConfig::default()
    };
    window
        .save_config_setting("user_commands", &vec![echo, touch, missing])
        .unwrap();
    assert_eq!(user_ids(), ["user.echo", "user.touch", "user.missing"]);

    // Ask, then confirm, then the output window with the exit code.
    run_command(window, "user.echo");
    let dialog = dialog_with(&harness, "user-command-ask");
    let form: gtk::Widget = dialog.clone().upcast();
    named::<gtk::Entry>(&form, "user-command-ask-0").set_text("hello $(x)");
    shots("user-command-ask");
    named::<gtk::Button>(&form, "user-command-ask-run").emit_clicked();
    answer(&harness, "run");
    let dialog = dialog_with(&harness, "user-command-output");
    let output: gtk::Widget = dialog.clone().upcast();
    let text = named::<gtk::TextView>(&output, "user-command-output-text");
    let buffer = text.buffer();
    let shown = buffer
        .text(&buffer.start_iter(), &buffer.end_iter(), false)
        .to_string();
    assert!(shown.contains("out:hello $(x)"), "{shown}");
    assert!(shown.contains("err"), "{shown}");
    assert_eq!(
        named::<gtk::Label>(&output, "user-command-output-status").label(),
        "Exit code 3"
    );
    shots("user-command-output");
    dialog.close();
    Harness::pump(Duration::from_millis(300));

    // Cancelling the confirmation runs nothing; confirming runs it.
    let ran = harness.directory.join("work/ran.txt");
    run_command(window, "user.touch");
    answer(&harness, "cancel");
    Harness::pump(Duration::from_millis(500));
    assert!(!ran.exists());
    run_command(window, "user.touch");
    answer(&harness, "run");
    harness.wait("ran.txt", &|| ran.exists());

    // A program that does not exist is reported, not run.
    run_command(window, "user.missing");
    Harness::pump(Duration::from_millis(400));
    assert!(window.visible_dialog().is_none());
}

/// Two buttons and the menu; the menu names the rest.
fn the_row_has_two_buttons_and_a_menu(row: &gtk::Widget) {
    // Two buttons and the menu; the menu names the rest.
    let controls = descendants(row);
    let shown: Vec<String> = controls
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::Button>())
        .filter_map(gtk::prelude::WidgetExt::tooltip_text)
        .map(Into::into)
        .collect();
    assert_eq!(shown, ["Edit command", "Delete command"]);
    let menu = controls
        .iter()
        .find_map(|widget| widget.downcast_ref::<gtk::MenuButton>())
        .expect("the More actions menu");
    assert_eq!(menu.tooltip_text().as_deref(), Some("More actions"));
    let model = menu.menu_model().expect("a menu");
    let labels: Vec<String> = (0..model.n_items())
        .filter_map(|index| {
            model
                .item_attribute_value(index, "label", None)
                .and_then(|value| value.get::<String>())
        })
        .collect();
    assert_eq!(
        labels,
        ["Duplicate command", "Move command up", "Move command down"]
    );
    // The first cannot move up.
    assert!(row.activate_action("command.up", None).is_ok());
    Harness::pump(Duration::from_millis(200));
    assert_eq!(user_ids(), ["user.one", "user.two"]);
    menu.popup();
    Harness::pump(Duration::from_millis(300));
    shots("user-commands-more-menu");
    menu.popdown();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn the_list_editor_validates_duplicates_reorders_and_deletes() {
    let harness = Harness::new("user-command-editor");
    let window = &harness.window;
    window
        .save_config_setting(
            "user_commands",
            &vec![
                writer(&harness, "one", "one.txt", &[]),
                writer(&harness, "two", "two.txt", &[]),
            ],
        )
        .unwrap();
    assert_eq!(user_ids(), ["user.one", "user.two"]);
    let (close, root) = crate::settings::test_open_page(window, "user-commands");
    let button = |tooltip: &str, row: &str| -> gtk::Button {
        let row: gtk::Widget = named(&root, &format!("user-command-row-{row}"));
        descendants(&row)
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
            .find(|button| button.tooltip_text().as_deref() == Some(tooltip))
            .unwrap_or_else(|| panic!("no button {tooltip}"))
    };
    let row = |id: &str| -> gtk::Widget { named(&root, &format!("user-command-row-{id}")) };
    // What the "More actions" menu of a row does.
    let more = |action: &str, id: &str| {
        row(id)
            .activate_action(&format!("command.{action}"), None)
            .unwrap_or_else(|error| panic!("{action} {id}: {error}"));
    };
    the_row_has_two_buttons_and_a_menu(&row("one"));

    // Duplicate: a copy with its own id right after the original.
    more("duplicate", "one");
    Harness::pump(Duration::from_millis(300));
    let ids = |window: &LcmdWindow| -> Vec<String> {
        window
            .config_snapshot()
            .user_commands
            .into_iter()
            .map(|command| command.id)
            .collect()
    };
    assert_eq!(ids(window), ["one", "one-2", "two"]);
    assert_eq!(user_ids(), ["user.one", "user.one-2", "user.two"]);

    shots("user-commands-page");

    // Move down and up: the registry follows the order.
    more("down", "one");
    Harness::pump(Duration::from_millis(300));
    assert_eq!(ids(window), ["one-2", "one", "two"]);
    assert_eq!(user_ids(), ["user.one-2", "user.one", "user.two"]);
    more("up", "two");
    Harness::pump(Duration::from_millis(300));
    assert_eq!(ids(window), ["one-2", "two", "one"]);

    // Edit: an id of another command is refused.
    button("Edit command", "two").emit_clicked();
    let dialog = dialog_with(&harness, "user-command-form");
    let form: gtk::Widget = dialog.clone().upcast();
    let save: gtk::Button = named(&form, "user-command-save");
    assert!(save.is_sensitive());
    named::<libadwaita::EntryRow>(&form, "user-command-id").set_text("one");
    Harness::pump(Duration::from_millis(200));
    assert!(!save.is_sensitive());
    assert!(named::<gtk::Label>(&form, "user-command-error").is_visible());
    // A template that does not parse is refused too.
    named::<libadwaita::EntryRow>(&form, "user-command-id").set_text("two");
    named::<gtk::TextView>(&form, "user-command-arguments")
        .buffer()
        .set_text("{nope}");
    Harness::pump(Duration::from_millis(200));
    assert!(!save.is_sensitive());
    named::<gtk::TextView>(&form, "user-command-arguments")
        .buffer()
        .set_text("{path}");
    named::<libadwaita::EntryRow>(&form, "user-command-title").set_text("Second");
    Harness::pump(Duration::from_millis(200));
    assert!(save.is_sensitive());
    save.emit_clicked();
    Harness::pump(Duration::from_millis(300));
    let edited = &window.config_snapshot().user_commands[1];
    assert_eq!(
        (edited.id.as_str(), edited.title.as_str()),
        ("two", "Second")
    );
    assert_eq!(edited.arguments, ["{path}"]);
    assert_eq!(
        lcmd_app::command_surfaces::registry()
            .get("user.two")
            .unwrap()
            .title,
        "Second"
    );

    // Delete.
    button("Delete command", "one-2").emit_clicked();
    Harness::pump(Duration::from_millis(300));
    assert_eq!(ids(window), ["two", "one"]);
    assert_eq!(user_ids(), ["user.two", "user.one"]);
    close();
    // The narrowest window there is to fit.
    window.set_default_size(360, 700);
    Harness::pump(Duration::from_millis(600));
    let (close, page) = crate::settings::test_open_page(window, "user-commands");
    // A narrow window starts with the list of pages.
    page.ancestor(libadwaita::NavigationSplitView::static_type())
        .and_downcast::<libadwaita::NavigationSplitView>()
        .expect("the split view")
        .set_show_content(true);
    Harness::pump(Duration::from_millis(600));
    shots("user-commands-page-360");
    // Nothing on the page is wider than the window, so nothing is cut off.
    // (Xvfb without a window manager takes some of it for borders.)
    let min = page.measure(gtk::Orientation::Horizontal, -1).0;
    assert!(min <= page.width(), "{min} in {}", page.width());
    assert!(page.width() <= 370, "{}", page.width());
    close();
}

/// Run in the embedded terminal: the line goes into its shell, in the chosen
/// folder, with every value quoted; the panel shows and the panels refresh.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[cfg(embedded_terminal)]
fn a_command_can_run_in_the_embedded_terminal() {
    let harness = Harness::new("user-command-embedded");
    let window = &harness.window;
    let mut command = writer(
        &harness,
        "embedded",
        "embedded-out.txt",
        &["{name}", "{ask:Word}"],
    );
    command.run = lcmd_core::RunMode::EmbeddedTerminal;
    // The cursor is gone for a moment while a panel reloads; the second
    // command needs it.
    command.refresh_after = false;
    command.working_folder = lcmd_core::WorkingFolder::OtherPanel;
    // The same through the shell: its line is quoted for the shell that runs
    // in the terminal too (on Windows not the one of background commands).
    let mut shell_command = writer(
        &harness,
        "embedded-shell",
        "embedded-shell-out.txt",
        &["{name}", "$(x)"],
    );
    shell_command.run = lcmd_core::RunMode::EmbeddedTerminal;
    shell_command.working_folder = lcmd_core::WorkingFolder::OtherPanel;
    shell_command.shell = true;
    window
        .save_config_setting("user_commands", &vec![command, shell_command])
        .unwrap();
    // The other panel's folder differs from the active one.
    let other = harness.directory.join("work/sub");
    window.dispatch(Msg::SwitchActiveTo(Side::Right));
    window.dispatch(Msg::Navigate(lcmd_core::Location::local(&other)));
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    Harness::pump(Duration::from_millis(500));
    cursor_on(window, "gamma.txt");
    run_command(window, "user.embedded");
    let dialog = dialog_with(&harness, "user-command-ask");
    let form: gtk::Widget = dialog.clone().upcast();
    named::<gtk::Entry>(&form, "user-command-ask-0").set_text("it's $(x)");
    named::<gtk::Button>(&form, "user-command-ask-run").emit_clicked();
    let written = other.join("embedded-out.txt");
    harness.wait("the file the terminal wrote", &|| {
        std::fs::read_to_string(&written).is_ok_and(|text| !text.is_empty())
    });
    assert_eq!(
        std::fs::read_to_string(&written).unwrap(),
        "gamma.txt\nit's $(x)\n"
    );
    // Nothing is typed into a terminal that is still busy.
    harness.wait("the prompt", &|| window.terminal_is_idle());
    run_command(window, "user.embedded-shell");
    let written = other.join("embedded-shell-out.txt");
    harness.wait("the file the shell line wrote", &|| {
        std::fs::read_to_string(&written).is_ok_and(|text| !text.is_empty())
    });
    assert_eq!(
        std::fs::read_to_string(&written).unwrap(),
        "gamma.txt\n$(x)\n"
    );
}

/// Run in an external terminal (a stand-in script takes the place of the
/// terminal program): the program runs in the chosen folder, the list of
/// marked files is there while it runs and deleted afterwards.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[cfg(unix)]
fn a_command_can_run_in_an_external_terminal_and_its_list_file_is_deleted() {
    use std::os::unix::fs::PermissionsExt;
    let harness = Harness::new("user-command-external");
    let window = &harness.window;
    // `terminal -e program args…`: run the program, with no input to wait for.
    let terminal = harness.directory.join("fake-terminal");
    std::fs::write(
        &terminal,
        "#!/bin/sh\nshift\n\"$@\" < /dev/null > /dev/null 2>&1\n",
    )
    .unwrap();
    std::fs::set_permissions(&terminal, std::fs::Permissions::from_mode(0o755)).unwrap();
    window
        .save_config_setting("terminal.external_command", &terminal.to_str().unwrap())
        .unwrap();
    let command = UserCommandConfig {
        id: "external".to_owned(),
        program: "sh".to_owned(),
        arguments: vec![
            "-c".to_owned(),
            "printf '%s' \"$1\" > list-path.txt; cat \"$1\" > list-copy.txt".to_owned(),
            "sh".to_owned(),
            "{marked_list}".to_owned(),
        ],
        run: lcmd_core::RunMode::ExternalTerminal,
        ..UserCommandConfig::default()
    };
    window
        .save_config_setting("user_commands", &vec![command])
        .unwrap();
    mark(window, &["alpha.txt", "gamma.txt"]);
    run_command(window, "user.external");
    let work = harness.directory.join("work");
    let copy = read_when_written(&harness, "list-copy.txt", "the terminal");
    assert_eq!(
        copy,
        format!("{0}/alpha.txt\n{0}/gamma.txt\n", work.display())
    );
    let list = std::path::PathBuf::from(read_when_written(&harness, "list-path.txt", "the path"));
    assert!(list.to_string_lossy().contains("lcmd-list-"));
    harness.wait("the list file to be deleted", &|| !list.exists());
}

/// How the last user command script ended (`None` while it runs).
fn script_outcome() -> Option<Result<(), String>> {
    crate::commands::user_scripts::LAST_OUTCOME.with_borrow(Clone::clone)
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_script_command_marks_files_by_size_and_copies_them_to_the_other_panel() {
    let harness = Harness::new("user-script-copy");
    let window = &harness.window;
    let work = harness.directory.join("work");
    std::fs::write(work.join("big.bin"), vec![b'x'; 5000]).unwrap();
    std::fs::write(work.join("huge.bin"), vec![b'y'; 8000]).unwrap();
    window.dispatch(Msg::Refresh);
    window.dispatch(Msg::SwitchActiveTo(Side::Right));
    window.dispatch(Msg::Navigate(lcmd_core::Location::local(work.join("sub"))));
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.wait("both panels listed", &|| {
        window.panel(Side::Left).entries().len() >= 6
            && window.location(Side::Right) == lcmd_core::Location::local(work.join("sub"))
    });

    // Preferences > User commands > Add command, as a script.
    let (close, root) = crate::settings::test_open_page(window, "user-commands");
    named::<gtk::Button>(&root, "user-commands-add").emit_clicked();
    let dialog = dialog_with(&harness, "user-command-form");
    let form: gtk::Widget = dialog.clone().upcast();
    named::<libadwaita::EntryRow>(&form, "user-command-title").set_text("Copy big files");
    named::<libadwaita::ComboRow>(&form, "user-command-kind").set_selected(1);
    Harness::pump(Duration::from_millis(200));
    let script: gtk::TextView = named(&form, "user-command-script");
    assert!(script.is_mapped(), "the script editor is shown for scripts");
    assert!(!named::<libadwaita::EntryRow>(&form, "user-command-program").is_visible());
    let save: gtk::Button = named(&form, "user-command-save");
    // An empty script cannot be saved; one with a syntax error names its line.
    assert!(!save.is_sensitive());
    script.buffer().set_text("let big = 1;\nlet = ;");
    Harness::pump(Duration::from_millis(200));
    let error: gtk::Label = named(&form, "user-command-error");
    assert!(
        error.is_visible() && error.label().contains("line 2"),
        "{}",
        error.label()
    );
    assert!(!save.is_sensitive());
    script.buffer().set_text(
        "let big = files.filter(|f| !f.is_dir && f.size > 1000);\n\
         set_marks(big);\n\
         copy_files(big, other_folder);\n",
    );
    Harness::pump(Duration::from_millis(200));
    assert!(save.is_sensitive(), "{}", error.label());
    shots("user-script-form");
    save.emit_clicked();
    Harness::pump(Duration::from_millis(300));
    close();
    let saved = window.config_snapshot().user_commands;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].kind, lcmd_core::UserCommandKind::Script);
    assert!(saved[0].script.contains("copy_files"));
    assert_eq!(user_ids(), ["user.copy-big-files"]);

    // Its shortcut runs it.
    window
        .save_config_setting(
            "keymap.bindings",
            &std::collections::BTreeMap::from([(
                "user.copy-big-files".to_owned(),
                vec!["<Control><Alt>j".to_owned()],
            )]),
        )
        .unwrap();
    harness.press(&["Control_L+Alt_L+j"]);
    let copied = |name: &str| work.join("sub").join(name);
    harness.wait("the copies", &|| {
        std::fs::metadata(copied("big.bin")).is_ok_and(|m| m.len() == 5000)
            && std::fs::metadata(copied("huge.bin")).is_ok_and(|m| m.len() == 8000)
    });
    assert_eq!(script_outcome(), Some(Ok(())));
    assert!(!copied("alpha.txt").exists());
    let mut marked: Vec<String> = window
        .operation_entries(Side::Left)
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    marked.sort();
    assert_eq!(marked, ["big.bin", "huge.bin"]);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_script_asks_the_user_and_its_error_names_the_line() {
    let harness = Harness::new("user-script-error");
    let window = &harness.window;
    let script = |id: &str, text: &str| UserCommandConfig {
        id: id.to_owned(),
        title: id.to_owned(),
        kind: lcmd_core::UserCommandKind::Script,
        script: text.to_owned(),
        ..UserCommandConfig::default()
    };
    window
        .save_config_setting(
            "user_commands",
            &vec![
                script(
                    "asks",
                    "let n = ask(\"How many?\", \"2\");\nset_clipboard(n);\nnosuch(n);\n",
                ),
                script(
                    "choice",
                    "let c = choose(\"Pick\", [\"one\", \"two\"]);\nif confirm(`Take ${c}?`) { message(c); } else { throw \"declined\"; }",
                ),
            ],
        )
        .unwrap();
    assert_eq!(user_ids(), ["user.asks", "user.choice"]);

    run_command(window, "user.asks");
    let dialog = dialog_with(&harness, "user-script-ask");
    let form: gtk::Widget = dialog.clone().upcast();
    let entry: gtk::Entry = named(&form, "user-script-ask-text");
    assert_eq!(entry.text(), "2");
    entry.set_text("7");
    shots("user-script-ask");
    named::<gtk::Button>(&form, "user-script-ask-ok").emit_clicked();
    harness.wait("the script to end", &|| script_outcome().is_some());
    let Some(Err(error)) = script_outcome() else {
        panic!("{:?}", script_outcome());
    };
    assert!(error.contains("line 3"), "{error}");
    assert!(error.contains("nosuch"), "{error}");

    // A choice, then a yes or no question; No makes the script throw.
    run_command(window, "user.choice");
    let dialog = dialog_with(&harness, "user-script-choose");
    let form: gtk::Widget = dialog.clone().upcast();
    named::<gtk::DropDown>(&form, "user-script-choose-list").set_selected(1);
    named::<gtk::Button>(&form, "user-script-choose-ok").emit_clicked();
    Harness::pump(Duration::from_millis(300));
    answer(&harness, "no");
    harness.wait("the second script to end", &|| script_outcome().is_some());
    let Some(Err(error)) = script_outcome() else {
        panic!("{:?}", script_outcome());
    };
    assert!(error.contains("declined"), "{error}");
    assert!(error.contains("line 2"), "{error}");

    // Closing the question (Escape) answers () and the script goes on.
    run_command(window, "user.choice");
    let dialog = dialog_with(&harness, "user-script-choose");
    dialog.close();
    Harness::pump(Duration::from_millis(300));
    answer(&harness, "yes");
    harness.wait("the third script to end", &|| script_outcome().is_some());
    assert_eq!(script_outcome(), Some(Ok(())));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_shortcut_of_a_saved_command_works_right_after_the_start() {
    let harness = Harness::configured("user-command-start", |directory, config| {
        config.user_commands = vec![writer_in(directory, "saved", "saved.txt", &["ran"])];
        config
            .keymap
            .bindings
            .insert("user.saved".to_owned(), vec!["<Control><Alt>k".to_owned()]);
    });
    harness.press(&["Control_L+Alt_L+k"]);
    let written = read_when_written(&harness, "saved.txt", "the shortcut");
    assert!(written.contains("ran"), "{written:?}");
}

/// The question that is open before a script starts a program, with its
/// check, which is off each time.
fn program_question(
    harness: &Harness,
    window: &LcmdWindow,
    program: &str,
) -> (
    crate::dialogs::question_dialog::QuestionDialog,
    gtk::CheckButton,
) {
    use crate::dialogs::question_dialog::QuestionDialog;
    let found = || {
        window
            .visible_dialog()
            .and_downcast::<QuestionDialog>()
            .filter(|dialog| dialog.body().contains(program))
    };
    harness.wait(&format!("the question about {program}"), &|| {
        found().is_some()
    });
    let dialog = found().unwrap();
    let check: gtk::CheckButton = named(dialog.upcast_ref(), "user-script-run-all");
    assert!(!check.is_active(), "the check starts off");
    assert_eq!(dialog.default_response().as_deref(), Some("run"));
    (dialog, check)
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn a_script_runs_the_other_programs_of_a_run_without_asking() {
    let harness = Harness::new("user-script-programs");
    let window = &harness.window;
    let work = harness.directory.join("work");
    let command = |id: &str, names: [&str; 3]| {
        let lines = names.map(|name| {
            let (program, arguments) = test_program::write_arguments(&harness.directory, name);
            let arguments: Vec<String> = arguments
                .iter()
                .map(|a| format!("{a:?}"))
                .chain([format!("{name:?}")])
                .collect();
            format!("run({program:?}, [{}]);", arguments.join(", "))
        });
        UserCommandConfig {
            id: id.to_owned(),
            title: id.to_owned(),
            kind: lcmd_core::UserCommandKind::Script,
            script: lines.join("\n"),
            confirm: true,
            ..UserCommandConfig::default()
        }
    };
    window
        .save_config_setting(
            "user_commands",
            &vec![command("three", ["one.out", "two.out", "three.out"])],
        )
        .unwrap();
    let made = || {
        ["one.out", "two.out", "three.out"].map(|name| {
            let path = work.join(name);
            let made = path.exists();
            let _ = std::fs::remove_file(path);
            made
        })
    };
    let ended = || {
        harness.wait("the script to end", &|| script_outcome().is_some());
        script_outcome().unwrap()
    };

    // Allowed once: the next program is asked about again. Refusing with the
    // check set runs nothing.
    run_command(window, "user.three");
    let (dialog, _) = program_question(&harness, window, "one.out");
    dialog.respond("run");
    let (dialog, check) = program_question(&harness, window, "two.out");
    check.set_active(true);
    dialog.respond("cancel");
    assert!(ended().is_err());
    assert_eq!(made(), [true, false, false]);

    // The run after a refusal asks, and allowed for the run it asks no more.
    run_command(window, "user.three");
    let (dialog, check) = program_question(&harness, window, "one.out");
    shots("user-script-run");
    crate::tests::test_input::resize_shown_window(window, 360, 640);
    Harness::pump(Duration::from_millis(600));
    assert!(dialog.width() <= 360, "{}", dialog.width());
    shots("user-script-run-360");
    crate::tests::test_input::resize_shown_window(window, 1100, 800);
    Harness::pump(Duration::from_millis(400));
    check.set_active(true);
    dialog.respond("run");
    assert_eq!(ended(), Ok(()));
    assert_eq!(made(), [true, true, true]);

    // The next run asks again, and Escape refuses whatever the check says.
    run_command(window, "user.three");
    let (dialog, check) = program_question(&harness, window, "one.out");
    check.set_active(true);
    dialog.close();
    assert!(ended().is_err());
    assert_eq!(made(), [false, false, false]);

    // Two scripts at once, in two windows: the answer of one is not the
    // other's.
    // Its configuration is read from the same folder.
    let store = lcmd_core::ConfigStore::open(Some(&harness.directory.join("config"))).unwrap();
    let other = LcmdWindow::new(
        &window
            .application()
            .and_downcast::<libadwaita::Application>()
            .unwrap(),
        lcmd_core::AppState::new(
            lcmd_core::Location::local(&work),
            lcmd_core::Location::local(&work),
        ),
        crate::window::WindowOptions {
            show_parent: true,
            parallelism: 1,
            config: store.config().clone(),
            config_store: std::rc::Rc::new(std::cell::RefCell::new(Some(store))),
        },
    );
    other.present();
    harness.wait("the second window", &|| other.is_mapped());
    run_command(window, "user.three");
    let (first, first_check) = program_question(&harness, window, "one.out");
    run_command(&other, "user.three");
    let (second, _) = program_question(&harness, &other, "one.out");
    first_check.set_active(true);
    first.respond("run");
    second.respond("run");
    let (second, _) = program_question(&harness, &other, "two.out");
    assert!(window.visible_dialog().is_none());
    second.respond("cancel");
    harness.wait("the other window's script to end", &|| {
        other.visible_dialog().is_none() && work.join("three.out").exists()
    });
    assert_eq!(made(), [true, true, true]);
    other.close();
}

/// Tab leaves the multi-line fields of the command form: a text view that
/// takes it keeps the keyboard focus for good.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn tab_leaves_the_multi_line_fields_of_the_command_form() {
    let harness = Harness::new("user-command-tab");
    let (close, root) = crate::settings::test_open_page(&harness.window, "user-commands");
    named::<gtk::Button>(&root, "user-commands-add").emit_clicked();
    let dialog = dialog_with(&harness, "user-command-form");
    let form: gtk::Widget = dialog.clone().upcast();
    let arguments: gtk::TextView = named(&form, "user-command-arguments");
    arguments.buffer().set_text("one");
    arguments.grab_focus();
    harness.wait("the focus in the arguments", &|| arguments.has_focus());

    let text = || {
        let buffer = arguments.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), true)
            .to_string()
    };
    // The keys reach the field. The first press only gives the window the
    // keyboard focus of the X server, which has no window manager.
    harness.press(&["Shift_L"]);
    harness.press(&["End", "x"]);
    harness.wait("the typed letter", &|| text() == "onex");
    harness.press(&["Tab"]);
    harness.wait("the focus to leave", &|| !arguments.has_focus());
    assert_eq!(text(), "onex");
    assert!(!named::<gtk::TextView>(&form, "user-command-script").accepts_tab());
    close();
}
