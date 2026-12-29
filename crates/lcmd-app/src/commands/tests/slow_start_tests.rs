//! GUI tests of starting something on a computer that is off (a hanging
//! mount): the lookup is held back, the window goes on answering, Cancel gives
//! the start up. Each test is ignored and runs in its own process on an
//! isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::{Side, UserCommandConfig, UserCommandKind};

use super::dynamic_commands_tests::Harness;
use crate::launch::launch_context::seam;
use crate::operations::destination::HOLD;
use crate::panel::interactions::launch_seam;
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

fn widgets(window: &LcmdWindow) -> Vec<gtk::Widget> {
    fn walk(widget: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
        out.push(widget.clone());
        let mut child = widget.first_child();
        while let Some(next) = child {
            child = next.next_sibling();
            walk(&next, out);
        }
    }
    let mut all = Vec::new();
    walk(window.upcast_ref(), &mut all);
    all
}

fn shows(window: &LcmdWindow, text: &str) -> bool {
    widgets(window).iter().any(|widget| {
        widget
            .downcast_ref::<gtk::Label>()
            .is_some_and(|label| label.is_mapped() && label.label().contains(text))
    })
}

fn cancel(harness: &Harness) {
    let find = || {
        widgets(&harness.window).into_iter().find_map(|widget| {
            widget
                .downcast::<gtk::Button>()
                .ok()
                .filter(|button| button.is_mapped() && button.label().as_deref() == Some("Cancel"))
        })
    };
    harness.wait("a toast with Cancel", &|| find().is_some());
    find().unwrap().emit_clicked();
}

/// The main loop runs for a while: a timer of its own fires, repeatedly.
fn answers() {
    let ticks = Rc::new(Cell::new(0));
    let counted = Rc::clone(&ticks);
    let timer = glib::timeout_add_local(Duration::from_millis(50), move || {
        counted.set(counted.get() + 1);
        glib::ControlFlow::Continue
    });
    Harness::pump(Duration::from_millis(1500));
    timer.remove();
    assert!(ticks.get() > 10, "the main loop ran {} times", ticks.get());
}

fn hold(held: bool) {
    HOLD.store(held, Ordering::Relaxed);
}

fn cursor_on(harness: &Harness, name: &str) {
    let selection = harness.window.panel(Side::Left).selection();
    let find = || {
        (0..selection.n_items()).find(|&index| {
            selection
                .item(index)
                .and_downcast::<crate::panel::EntryObject>()
                .is_some_and(|row| row.name() == name)
        })
    };
    harness.wait(name, &|| find().is_some());
    selection.set_selected(find().unwrap());
    Harness::pump(Duration::from_millis(200));
}

fn run_command(window: &LcmdWindow, id: &str) {
    gio::prelude::ActionGroupExt::activate_action(
        window,
        "run-user-command",
        Some(&id.to_variant()),
    );
}

fn save(window: &LcmdWindow, command: UserCommandConfig) {
    window
        .save_config_setting("user_commands", &vec![command])
        .unwrap();
    Harness::pump(Duration::from_millis(300));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_script_copy_to_a_folder_that_does_not_answer_waits_off_the_main_thread() {
    let harness = Harness::new("slow-script-copy");
    let window = &harness.window;
    let far = harness.directory.join("far");
    std::fs::create_dir(&far).unwrap();
    save(
        window,
        UserCommandConfig {
            id: "copy".into(),
            title: "Copy far".into(),
            kind: UserCommandKind::Script,
            script: format!(
                "copy_files(cursor, \"{}\");\nset_marks(cursor);",
                far.display()
            ),
            ..UserCommandConfig::default()
        },
    );
    cursor_on(&harness, "beta.txt");
    let marked = || window.operation_marks_of(Side::Left).len();
    let outcome = || crate::commands::user_scripts::LAST_OUTCOME.with_borrow(Clone::clone);

    hold(true);
    run_command(window, "user.copy");
    answers();
    assert_eq!(window.operations().test_job_ids().len(), 0);
    // What the script did next waits for the copy to be queued.
    assert_eq!(marked(), 0);
    assert!(shows(window, "Running Copy far"));
    cancel(&harness);
    harness.wait("the script to end", &|| outcome().is_some());
    assert!(outcome().unwrap().is_err(), "it was cancelled");
    hold(false);
    Harness::pump(Duration::from_millis(500));
    assert!(!far.join("beta.txt").exists());
    assert_eq!(marked(), 0);

    hold(true);
    run_command(window, "user.copy");
    Harness::pump(Duration::from_millis(500));
    hold(false);
    harness.wait("the copy", &|| far.join("beta.txt").exists());
    harness.wait("the marks", &|| marked() == 1);
    assert_eq!(outcome(), Some(Ok(())));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_program_is_started_once_its_folder_answers_unless_cancelled() {
    let harness = Harness::new("slow-program");
    let window = &harness.window;
    let started = harness.directory.join("work/started");
    save(
        window,
        UserCommandConfig {
            id: "touch".into(),
            title: "Touch".into(),
            program: "touch".into(),
            arguments: vec!["started".into()],
            refresh_after: false,
            ..UserCommandConfig::default()
        },
    );

    hold(true);
    run_command(window, "user.touch");
    answers();
    assert!(shows(window, "Starting Touch"));
    shots("slow-start");
    assert!(!started.exists());
    cancel(&harness);
    hold(false);
    Harness::pump(Duration::from_millis(1000));
    assert!(!started.exists(), "cancelled: nothing is started");

    hold(true);
    run_command(window, "user.touch");
    Harness::pump(Duration::from_millis(500));
    assert!(!started.exists());
    hold(false);
    harness.wait("the program", &|| started.exists());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_file_that_does_not_answer_is_opened_later_or_not_at_all() {
    let harness = Harness::new("slow-open");
    let window = &harness.window;
    cursor_on(&harness, "beta.txt");
    let enter = || window.interactions().activate("context-open");
    let _ = seam::take();

    hold(true);
    enter();
    answers();
    assert_eq!(seam::take().len(), 0);
    shots("slow-open");
    cancel(&harness);
    hold(false);
    Harness::pump(Duration::from_millis(1000));
    assert_eq!(seam::take().len(), 0, "cancelled: nothing is opened");

    // A second Enter while the file is being looked at opens nothing more.
    hold(true);
    enter();
    Harness::pump(Duration::from_millis(500));
    enter();
    Harness::pump(Duration::from_millis(500));
    hold(false);
    Harness::pump(Duration::from_millis(1500));
    assert_eq!(seam::take().len(), 1);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_shell_that_hangs_does_not_block_the_window_and_its_error_is_shown() {
    let harness = Harness::new("slow-shell");
    let window = &harness.window;
    cursor_on(&harness, "beta.txt");
    let (release, held) = std::sync::mpsc::channel::<()>();
    launch_seam::hang_shell(move || {
        // Ends by itself so that a failure cannot hang the run.
        let _ = held.recv_timeout(PATIENCE);
        Err(std::io::Error::other("no such share"))
    });
    window.interactions().activate("context-open");
    answers();
    assert!(!shows(window, "no such share"));
    release.send(()).unwrap();
    harness.wait("the error", &|| shows(window, "no such share"));
}

fn entry(harness: &Harness, name: &str) -> lcmd_core::Entry {
    cursor_on(harness, name);
    harness
        .window
        .panel(Side::Left)
        .entries()
        .iter()
        .find(|entry| entry.name == name)
        .map(|entry| (**entry).clone())
        .unwrap()
}

/// How many lines the started programs have written to `log`.
fn lines(log: &std::path::Path) -> usize {
    std::fs::read_to_string(log).map_or(0, |text| text.lines().count())
}

/// Appends a line to the file beside the one it is given.
const APPEND: &str = "sh -c 'echo started >>\"$1.log\"' sh %f";

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_command_of_a_file_association_waits_off_the_main_thread_and_runs_once() {
    let harness = Harness::new("slow-association");
    let window = &harness.window;
    window
        .save_config_setting(
            "associations",
            &vec![lcmd_core::AssociationConfig {
                mask: "*.txt".into(),
                command: APPEND.into(),
                ..lcmd_core::AssociationConfig::default()
            }],
        )
        .unwrap();
    let entry = entry(&harness, "beta.txt");
    let log = harness.directory.join("work/beta.txt.log");

    hold(true);
    window.interactions().open_default(&entry);
    answers();
    assert!(!log.exists());
    window.interactions().open_default(&entry);
    hold(false);
    harness.wait("the program", &|| log.exists());
    Harness::pump(Duration::from_millis(1000));
    assert_eq!(lines(&log), 1);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_command_of_a_launch_rule_waits_off_the_main_thread() {
    let harness = Harness::new("slow-rule");
    let window = &harness.window;
    let entry = entry(&harness, "beta.txt");
    let log = harness.directory.join("work/beta.txt.log");
    let rule = lcmd_core::platform::launch::LaunchRule {
        kind: lcmd_core::platform::launch::RuleKind::AnyFile,
        mask: "*.txt".into(),
        action: lcmd_core::platform::launch::LaunchAction::OpenWith,
        command: APPEND.into(),
        ..lcmd_core::platform::launch::LaunchRule::default()
    };

    hold(true);
    crate::launch::open_rule::open(window, &entry, &rule);
    answers();
    assert!(!log.exists());
    hold(false);
    harness.wait("the program", &|| log.exists());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_editor_command_waits_off_the_main_thread() {
    let harness = Harness::new("slow-editor");
    let window = &harness.window;
    window
        .save_config_setting("general.editor_cmd", &APPEND)
        .unwrap();
    crate::panel::interactions::editor_seam::allow_start();
    let file = harness.directory.join("work/beta.txt");
    let log = harness.directory.join("work/beta.txt.log");

    hold(true);
    window.interactions().open_in_editor(&file);
    answers();
    assert!(!log.exists());
    assert!(shows(window, "Starting"));
    hold(false);
    harness.wait("the editor", &|| log.exists());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_default_text_editor_waits_off_the_main_thread() {
    let harness = Harness::new("slow-default-editor");
    let window = &harness.window;
    let file = harness.directory.join("work/beta.txt");
    let _ = seam::take();

    hold(true);
    window.interactions().open_in_editor(&file);
    answers();
    assert_eq!(seam::take().len(), 0);
    hold(false);
    harness.wait("the editor", &|| !seam::take().is_empty());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn paths_of_the_command_line_are_looked_at_off_the_main_thread() {
    use clap::Parser;

    let harness = Harness::new("slow-command-line");
    let work = harness.directory.join("work");
    let cli = crate::cli::Cli::parse_from(["lcmd", "sub"]);
    let answer = Rc::new(std::cell::RefCell::new(None));

    hold(true);
    let told = Rc::clone(&answer);
    crate::cli::initial_within(cli, work.clone(), move |_, initial, errors| {
        told.replace(Some((format!("{initial:?}"), errors.len())));
    });
    answers();
    assert_eq!(*answer.borrow(), None);
    hold(false);
    harness.wait("the paths", &|| answer.borrow().is_some());
    let (initial, errors) = answer.take().unwrap();
    assert!(initial.contains("sub"), "{initial}");
    assert_eq!(errors, 0);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_call_of_another_program_is_answered_once_its_files_are() {
    let harness = Harness::new("slow-dbus");
    let window = &harness.window;
    let app = window
        .application()
        .and_downcast::<libadwaita::Application>()
        .unwrap();
    let uri = format!("file://{}/work/sub", harness.directory.display());
    let reply = Rc::new(std::cell::RefCell::new(None));

    hold(true);
    let told = Rc::clone(&reply);
    crate::launch::dbus_service::handle(
        &app,
        crate::launch::dbus_service::Call::Folders,
        vec![uri],
        move |result| {
            told.replace(Some(result));
        },
    );
    answers();
    assert!(reply.borrow().is_none());
    hold(false);
    harness.wait("the reply", &|| reply.borrow().is_some());
    assert_eq!(reply.take(), Some(Ok(())));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn nothing_reads_a_file_under_enter_before_it_answers() {
    let harness = Harness::new("slow-enter");
    let window = &harness.window;
    // A disk image by name only: telling needs reading it.
    std::fs::write(harness.directory.join("work/card.img"), vec![0; 4096]).unwrap();
    std::fs::write(
        harness.directory.join("work/box.zip"),
        b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
    )
    .unwrap();
    let here = window.location(Side::Left);
    for name in ["card.img", "box.zip"] {
        cursor_on(&harness, name);
        hold(true);
        window.activate_selected();
        answers();
        assert_eq!(
            window.location(Side::Left),
            here,
            "{name}: not looked at yet"
        );
        assert!(shows(window, &format!("Opening {name}")));
        cancel(&harness);
        hold(false);
        Harness::pump(Duration::from_millis(1000));
        assert_eq!(window.location(Side::Left), here, "{name}: cancelled");
    }

    cursor_on(&harness, "box.zip");
    hold(true);
    window.activate_selected();
    Harness::pump(Duration::from_millis(500));
    hold(false);
    harness.wait("the archive", &|| window.location(Side::Left) != here);
}
