//! After a crash lcmd says so at the next start and helps to report it.
//!
//! How a crash is known is in [`lcmd_core::diagnostics::run`]. This module
//! holds the marker of this run, writes the record of a panic next to it, and
//! at the start looks (on a thread of its own) for runs that ended in a crash.
//! Then the window shows one message with a button to the dialog, from which
//! a report can be saved. Nothing is sent, and no browser is opened.
//!
//! Every failure here is silent: this must never stand in the way.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::diagnostics::run::{self, Ended, Evidence, Run, RunInfo, Sources};
use lcmd_core::diagnostics::{self as core, Kind};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill as _, gettext};
use crate::window::LcmdWindow;
use crate::window::notice::Notice;

/// How long to wait before looking again for a core dump that is still being
/// written when lcmd is started again at once.
const LOOK_AGAIN: [u64; 3] = [2, 5, 10];
/// The longest `coredumpctl` may take.
const COREDUMPCTL_LIMIT: Duration = Duration::from_secs(10);
/// The lines of the diagnostic log that go into a report.
const LOG_LINES: usize = 100;

static RUN: Mutex<Option<Run>> = Mutex::new(None);
static PANIC_PATH: OnceLock<PathBuf> = OnceLock::new();
static ERRORS: AtomicU32 = AtomicU32::new(0);
/// A run that ended is being looked at, or its message is still to come.
static PENDING: AtomicBool = AtomicBool::new(false);

thread_local! {
    static FOUND: RefCell<Option<async_channel::Receiver<Crash>>> = const { RefCell::new(None) };
}

/// A crash of an earlier run.
pub(crate) struct Crash {
    pub(crate) evidence: Evidence,
    /// The report without the facts about this installation, already free of
    /// what it must not hold.
    pub(crate) body: String,
    /// The runs to remove once the message is shown.
    ended: Vec<Ended>,
}

/// Marks this run and starts looking for earlier ones that crashed. Once per
/// process, at the start of the application that shows windows.
pub(crate) fn start(config_dir: Option<&Path>) {
    let Ok(state) = lcmd_core::resolve_state_dir(config_dir) else {
        return;
    };
    let dir = state.join(run::DIR_NAME);
    let info = RunInfo::current();
    let Ok(marker) = Run::begin(&dir, &info) else {
        return;
    };
    core::set_run_id(&info.id);
    *RUN.lock().unwrap_or_else(PoisonError::into_inner) = Some(marker);
    let _ = PANIC_PATH.set(run::panic_path(&dir, &info.id));

    let log_dir = core::default_log_dir(config_dir);
    let home = glib::home_dir();
    let (sender, receiver) = async_channel::bounded(1);
    PENDING.store(true, Ordering::Relaxed);
    let spawned = std::thread::Builder::new()
        .name("crash-check".to_owned())
        .spawn(move || {
            if let Some(crash) = check(&dir, &info.id, log_dir.as_deref(), &home) {
                let _ = sender.send_blocking(crash);
            }
        });
    if spawned.is_ok() {
        FOUND.set(Some(receiver));
    } else {
        PENDING.store(false, Ordering::Relaxed);
    }
}

/// The orderly end of this run.
pub(crate) fn finish() {
    if let Some(marker) = RUN.lock().unwrap_or_else(PoisonError::into_inner).take() {
        marker.end();
    }
}

/// Whether a message about a crash may still come: the quick tour waits for it.
pub(crate) fn pending() -> bool {
    PENDING.load(Ordering::Relaxed)
}

/// Shows the message in `window` if the check finds a crash, once the start
/// has settled.
pub(crate) fn offer(window: &LcmdWindow) {
    #[cfg(all(debug_assertions, vte_terminal))]
    test_crash(window);
    let Some(found) = FOUND.take() else {
        return;
    };
    let weak = window.downgrade();
    glib::spawn_future_local(async move {
        let Ok(crash) = found.recv().await else {
            PENDING.store(false, Ordering::Relaxed);
            return;
        };
        loop {
            let Some(window) = weak.upgrade() else {
                return;
            };
            if crate::window::quick_tour::ready(&window) {
                show(&window, crash);
                break;
            }
            glib::timeout_future(Duration::from_millis(100)).await;
        }
        PENDING.store(false, Ordering::Relaxed);
    });
}

/// The message in the window.
pub(crate) fn show(window: &LcmdWindow, mut crash: Crash) {
    for ended in crash.ended.drain(..) {
        ended.discard();
    }
    super::breadcrumb(Kind::Info, "crash check: said that the last run crashed");
    let crash = Rc::new(crash);
    window.notify(
        Notice::new(gettext("lcmd closed unexpectedly last time."))
            .high()
            .timeout(0)
            .yielding()
            .action(gettext("Details…"), move |window| {
                present(window, &crash);
            }),
    );
}

/// Writes the record of a panic, from the panic hook. `report` is what
/// [`core::panic_report`] made.
pub(super) fn record_panic(report: &str) {
    let Some(path) = PANIC_PATH.get() else {
        return;
    };
    let home = glib::home_dir().to_string_lossy().into_owned();
    let mut text = format!(
        "lcmd {} ({}), {}-{}, {}\n",
        lcmd_core::VERSION,
        super::header::GIT_HASH.unwrap_or("no git hash"),
        std::env::consts::ARCH,
        std::env::consts::OS,
        core::timestamp_of(now()),
    );
    for line in report.lines() {
        text.push_str(&run::report_line(line, &home));
        text.push('\n');
    }
    let number = ERRORS.fetch_add(1, Ordering::Relaxed);
    if run::append_panic(path, number, &text).is_ok() {
        // Reached only if the main loop goes on: the error did not end lcmd.
        glib::idle_add_once(move || {
            let _ = run::mark_survived(path, number);
        });
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| i64::try_from(time.as_secs()).unwrap_or(0))
}

fn sources() -> Sources {
    #[allow(unused_mut)]
    let mut sources = Sources::of_system();
    // The tests of the program have no systemd that could keep a core dump.
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("LCMD_TEST_COREDUMPS") {
        sources.coredumps = Some(dir.into());
    }
    sources
}

/// The newest run that ended in a crash. Runs without any sign of one are
/// removed.
fn check(dir: &Path, own: &str, log_dir: Option<&Path>, home: &Path) -> Option<Crash> {
    let mut ended = run::claim_ended(dir, own);
    if ended.is_empty() {
        PENDING.store(false, Ordering::Relaxed);
        return None;
    }
    let sources = sources();
    let find = |ended: &[Ended]| {
        ended.iter().find_map(|run| {
            let record = run.panic_record();
            let evidence = Evidence::find(&run.info, record.as_ref(), &sources)?;
            Some((run.info.clone(), record, evidence))
        })
    };
    let mut found = find(&ended);
    if found.is_none() {
        PENDING.store(false, Ordering::Relaxed);
        if sources.coredumps.as_ref().is_some_and(|dir| dir.is_dir()) {
            for seconds in LOOK_AGAIN {
                std::thread::sleep(Duration::from_secs(seconds));
                found = find(&ended);
                if found.is_some() {
                    PENDING.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }
    }
    let Some((info, record, evidence)) = found else {
        for run in ended.drain(..) {
            run.discard();
        }
        super::breadcrumb(Kind::Info, "crash check: nothing to report");
        return None;
    };
    let body = body(
        &info,
        record.as_ref(),
        &evidence,
        log_dir,
        &home.to_string_lossy(),
    );
    Some(Crash {
        evidence,
        body,
        ended,
    })
}

fn body(
    info: &RunInfo,
    record: Option<&run::PanicRecord>,
    evidence: &Evidence,
    log_dir: Option<&Path>,
    home: &str,
) -> String {
    let mut body = String::new();
    let clean = |text: &str| {
        text.lines()
            .map(|line| run::report_line(line, home))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let started = core::timestamp_of(i64::try_from(info.started).unwrap_or(0));
    let _ = writeln!(
        body,
        "== The run that crashed ==\nlcmd {}\nstarted: {started}\nprocess: {}",
        info.version, info.pid
    );
    if let Some(record) = record.filter(|record| !record.text.is_empty()) {
        let _ = writeln!(
            body,
            "\n== Errors lcmd recorded ==\n{}",
            clean(&record.text)
        );
    }
    if let Some(path) = &evidence.coredump {
        let _ = writeln!(
            body,
            "\n== Core dump kept by systemd (not included) ==\n{}",
            clean(&path.display().to_string())
        );
        let summary = coredumpctl(info).map(|text| run::coredump_summary(&text));
        let _ = writeln!(
            body,
            "{}",
            summary.filter(|summary| !summary.is_empty()).map_or_else(
                || "coredumpctl gave no stack trace".to_owned(),
                |summary| clean(&summary)
            )
        );
    }
    if let Some(path) = &evidence.dump {
        let _ = writeln!(
            body,
            "\n== Memory dump written by Windows (not included) ==\n{}",
            clean(&path.display().to_string())
        );
    }
    // A recorded error brings the last events with it.
    if record.is_none_or(|record| record.text.is_empty()) {
        let tail = log_dir
            .map(|dir| run::log_tail(dir, &info.id, LOG_LINES))
            .unwrap_or_default();
        let events = if tail.is_empty() {
            "none were kept: the diagnostic log was off".to_owned()
        } else {
            clean(&tail.join("\n"))
        };
        let _ = writeln!(body, "\n== Last events ==\n{events}");
    }
    body
}

/// What `coredumpctl info` says about the process of `info`, if it can be
/// asked without rights and answers in time.
fn coredumpctl(info: &RunInfo) -> Option<String> {
    let mut command = Command::new("coredumpctl");
    command
        .args(["--no-pager", "info"])
        .arg(format!("COREDUMP_PID={}", info.pid))
        .arg(format!("_BOOT_ID={}", info.boot))
        .env("LC_ALL", "C.UTF-8")
        .env("SYSTEMD_COLORS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // The libraries of the AppImage are not the system tool's.
    if std::env::var_os("APPIMAGE").is_some() {
        command.env_remove("LD_LIBRARY_PATH");
    }
    let mut child = command.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.take(1024 * 1024).read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let deadline = Instant::now() + COREDUMPCTL_LIMIT;
    while child.try_wait().ok()?.is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    reader.join().ok()
}

/// The text of the report file.
pub(crate) fn report(crash: &Crash) -> String {
    let home = glib::home_dir().to_string_lossy().into_owned();
    let mut report = "lcmd crash report\n\n\
        This file may name files, folders and servers. Read it before you send it.\n\n\
        == This installation ==\n"
        .to_owned();
    for line in super::header_lines() {
        report.push_str(&run::report_line(&line, &home));
        report.push('\n');
    }
    report.push('\n');
    report.push_str(&crash.body);
    report
}

/// What the dialog says.
fn explanation(evidence: &Evidence) -> String {
    let mut paragraphs = vec![if evidence.panic {
        gettext("lcmd stopped on an internal error. The report has what it recorded about it.")
    } else {
        gettext("The system recorded a crash of lcmd. The report has what is known about it.")
    }];
    if let Some(path) = evidence.coredump.as_ref().or(evidence.dump.as_ref()) {
        let home = glib::home_dir().to_string_lossy().into_owned();
        paragraphs.push(
            // Translators: {path} is a file.
            gettext(
                "A memory dump is at {path}. It is not part of the report and can contain file \
                 names and text that lcmd had open: share it only with someone you trust.",
            )
            .fill(&[("path", &core::redact(&path.display().to_string(), &home))]),
        );
    }
    paragraphs.push(gettext(
        "To report the crash, save the report and attach it to a new issue at the address \
         below. Nothing is sent by itself.",
    ));
    paragraphs.push(gettext(
        "The report may name files, folders and servers, so read it before you send it.",
    ));
    paragraphs.join("\n\n")
}

/// The address a problem is reported at.
pub(crate) fn issues_address() -> String {
    format!("{}/issues", env!("CARGO_PKG_REPOSITORY"))
}

/// The dialog about a crash.
pub(crate) fn present(window: &LcmdWindow, crash: &Rc<Crash>) {
    let dialog = QuestionDialog::new(
        Some(&gettext("lcmd closed unexpectedly")),
        Some(&explanation(&crash.evidence)),
    );
    dialog.set_widget_name("crash-dialog");

    let address = issues_address();
    let row = adw::ActionRow::builder()
        .title(gettext("Issues page"))
        .subtitle(&address)
        .subtitle_selectable(true)
        .use_markup(false)
        .build();
    let copy = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text(gettext("Copy address"))
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .name("crash-copy-address")
        .build();
    copy.update_property(&[gtk::accessible::Property::Label(&gettext("Copy address"))]);
    copy.connect_clicked(move |button| button.clipboard().set_text(&address));
    row.add_suffix(&copy);
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .margin_top(12)
        // Room for the shadow of the card above the buttons.
        .margin_bottom(6)
        .build();
    list.append(&row);
    dialog.set_extra_child(Some(&list));

    dialog.add_response("close", &gettext("Close"));
    if super::folder_available() {
        dialog.add_response("folder", &gettext("Open log folder"));
    }
    dialog.add_response("save", &gettext("Save report…"));
    dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("save"));
    dialog.set_close_response("close");
    let weak = window.downgrade();
    let crash = crash.clone();
    dialog.connect_response(None, move |_, response| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        match response {
            "folder" => super::open_folder(&window),
            "save" => save(&window, &crash),
            _ => {}
        }
    });
    dialog.present(Some(window));
}

/// Asks for a place and writes the report there; the dialog comes back
/// afterwards, for the address.
fn save(window: &LcmdWindow, crash: &Rc<Crash>) {
    let text = report(crash);
    let weak = window.downgrade();
    let crash = crash.clone();
    choose_file(window, move |file| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let Some(file) = file else {
            present(&window, &crash);
            return;
        };
        let weak = window.downgrade();
        file.replace_contents_async(
            text.into_bytes(),
            None,
            false,
            gio::FileCreateFlags::PRIVATE,
            gio::Cancellable::NONE,
            move |result| {
                let Some(window) = weak.upgrade() else {
                    return;
                };
                present(&window, &crash);
                window.notify(match result {
                    Ok(_) => Notice::new(gettext("Report saved.")),
                    Err((_, error)) => Notice::new(
                        // Translators: {error} is the system's reason.
                        gettext("Cannot save the report: {error}")
                            .fill(&[("error", &error.message())]),
                    )
                    .high(),
                });
            },
        );
    });
}

/// The file chooser the report is saved with.
pub(crate) fn report_chooser() -> gtk::FileDialog {
    let chooser = gtk::FileDialog::builder()
        .title(gettext("Save crash report"))
        .initial_name("lcmd-crash-report.txt")
        .modal(true)
        .build();
    // Translators: the kind of files a file chooser offers to save.
    let name = gettext("Text files");
    crate::dialogs::dialog_defaults::set_file_type(&chooser, &name, "txt");
    chooser
}

#[cfg(not(test))]
fn choose_file(window: &LcmdWindow, chosen: impl FnOnce(Option<gio::File>) + 'static) {
    report_chooser().save(Some(window), gio::Cancellable::NONE, move |result| {
        chosen(result.ok());
    });
}

#[cfg(test)]
fn choose_file(_window: &LcmdWindow, chosen: impl FnOnce(Option<gio::File>) + 'static) {
    chosen(seam::CHOSEN.take().map(gio::File::for_path));
}

/// What the tests of the program make it do to itself (`LCMD_TEST_CRASH`), in
/// debug builds only. The process is made non-dumpable first, so that nothing
/// reaches the core dumps of the system the tests run on.
#[cfg(all(debug_assertions, vte_terminal))]
fn test_crash(window: &LcmdWindow) {
    let Ok(what) = std::env::var("LCMD_TEST_CRASH") else {
        return;
    };
    let window = window.clone();
    glib::timeout_add_local_once(Duration::from_secs(2), move || {
        if rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
            .is_err()
        {
            return;
        }
        match what.as_str() {
            "panic" => panic!("test panic in /run/media/someone/stick"),
            "abort" => std::process::abort(),
            "thread-panic" => {
                let _ = std::thread::spawn(|| panic!("test panic of a thread")).join();
            }
            "quit" => {
                gio::prelude::ActionGroupExt::activate_action(&window, "quit", None);
            }
            _ => {}
        }
    });
}

/// The GUI tests choose the file the report goes to, and make crashes up.
#[cfg(test)]
pub(crate) mod seam {
    use super::{Crash, Evidence, PathBuf};

    thread_local! {
        pub(crate) static CHOSEN: std::cell::Cell<Option<PathBuf>> =
            const { std::cell::Cell::new(None) };
    }

    pub(crate) fn crash(evidence: Evidence, body: &str) -> Crash {
        Crash {
            evidence,
            body: body.to_owned(),
            ended: Vec::new(),
        }
    }
}
