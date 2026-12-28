//! The Quit command and closing a main window: what is asked before running
//! jobs, unsaved edits or unapplied changes are lost.
//!
//! Quit closes every window of the application at once. Closing the last main
//! window ends the application too, so it asks the same question and ends the
//! same way. Closing one of several main windows leaves the jobs (they belong
//! to the application) and the tool windows, and asks only about what is
//! shown inside that window.
//!
//! libadwaita answers a close request of a window with a dialog open by closing
//! that dialog, before any handler here: so a dialog decides what closing its
//! window means. Unapplied properties ask on their own, the questions of jobs
//! move to another window or, over the last one, lead to [`may_close`]
//! (see [`crate::dialogs::take_over`]), and the question asked here stays.
//!
//! The application quits with the main windows still open, so that
//! [`session_windows::record_quit`](crate::window::session_windows::record_quit)
//! saves all of them; closing them one by one would leave only the last.
//! Whatever closing them would lose (running jobs, unsaved edits) is asked
//! about once for the whole application. While that question is open it
//! follows the jobs; when the last one ends well and nothing else is left to
//! lose, lcmd quits as asked, so that a logout goes on. A job that failed, or
//! ends with results to look at, keeps the question open and is named in it.
//!
//! A logout that does not close the windows (GNOME) is told by the inhibitor
//! of [`logout`](crate::window::logout) what would be lost; one that goes on
//! all the same ends the application, and [`stop_jobs_at_shutdown`] cancels
//! the jobs.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::prelude::*;
use libadwaita as adw;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill as _, gettext, ngettext};
use crate::window::{LcmdWindow, session_windows};

/// The longest wait for cancelled jobs to stop (one hung on a dead mount must
/// not keep the application alive).
const CANCEL_LIMIT: Duration = Duration::from_secs(10);

/// The question that waits for its answer, and what it takes to follow the
/// jobs it names.
struct Asked {
    dialog: glib::WeakRef<QuestionDialog>,
    window: glib::WeakRef<LcmdWindow>,
    ending: Ending,
    /// What the jobs that ended while the question was open would leave unseen.
    unseen: Vec<String>,
}

thread_local! {
    /// The question (of a Quit or a closing window) that waits for its answer.
    static QUESTION: RefCell<Option<Asked>> = const { RefCell::new(None) };
    /// Set while an update of the question waits to run.
    static UPDATE_DUE: Cell<bool> = const { Cell::new(false) };
    /// Set once [`proceed`] has cancelled the jobs and waits for them.
    static JOBS_CANCELLED: Cell<bool> = const { Cell::new(false) };
    /// Set while the application is on its way out.
    static QUITTING: Cell<bool> = const { Cell::new(false) };
}

/// What a question was asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// The Quit command.
    Quit,
    /// Closing the last main window, which quits.
    LastWindow,
    /// Closing a main window while others stay open.
    Window,
}

thread_local! {
    /// The bindings of Quit, shared by the controllers of the other windows.
    static KEYS: gio::ListStore = gio::ListStore::new::<gtk::Shortcut>();
    static KEYS_INSTALLED: Cell<bool> = const { Cell::new(false) };
}

/// The widget name of the dialog that records a shortcut: Quit's keys belong
/// to it while it is open.
pub(crate) const CAPTURE_DIALOG: &str = "shortcut-capture";

/// Whether the shortcut editor is recording a key in `window`.
pub(crate) fn recording_shortcut(window: &LcmdWindow) -> bool {
    adw::prelude::AdwApplicationWindowExt::visible_dialog(window)
        .is_some_and(|dialog| dialog.widget_name() == CAPTURE_DIALOG)
}

/// Makes `triggers` the keys of Quit in the windows that are not main windows
/// (the main windows handle it with their other shortcuts): the tool windows,
/// the job progress window and the rest.
pub(crate) fn set_keys(triggers: &[String]) {
    let shortcuts: Vec<gtk::Shortcut> = triggers
        .iter()
        .map(|trigger| {
            let action = gtk::CallbackAction::new(|widget, _| {
                let Some(window) = widget
                    .downcast_ref::<gtk::Window>()
                    .and_then(main_window_of)
                else {
                    return glib::Propagation::Proceed;
                };
                request(&window);
                glib::Propagation::Stop
            });
            gtk::Shortcut::new(gtk::ShortcutTrigger::parse_string(trigger), Some(action))
        })
        .collect();
    KEYS.with(|keys| keys.splice(0, keys.n_items(), &shortcuts));
    install_keys();
}

/// The main window `window` belongs to, else any open one.
fn main_window_of(window: &gtk::Window) -> Option<LcmdWindow> {
    std::iter::successors(Some(window.clone()), GtkWindowExt::transient_for)
        .find_map(|window| window.downcast::<LcmdWindow>().ok())
        .or_else(|| session_windows::open_windows().into_iter().next())
}

/// Gives every present and future toplevel but the main windows the keys of
/// Quit. Safe to call more than once.
fn install_keys() {
    if KEYS_INSTALLED.replace(true) {
        return;
    }
    let toplevels = gtk::Window::toplevels();
    let watched = RefCell::new(Vec::<glib::WeakRef<gtk::Window>>::new());
    let watch = move |toplevels: &gio::ListModel| {
        let mut watched = watched.borrow_mut();
        watched.retain(|weak| weak.upgrade().is_some());
        for window in (0..toplevels.n_items())
            .filter_map(|index| toplevels.item(index).and_downcast::<gtk::Window>())
            .filter(|window| !window.is::<LcmdWindow>())
        {
            if watched
                .iter()
                .any(|weak| weak.upgrade().as_ref() == Some(&window))
            {
                continue;
            }
            watched.push(window.downgrade());
            let controller = KEYS.with(gtk::ShortcutController::for_model);
            // Before the window's content: a text view or a list must not
            // swallow the keys.
            controller.set_propagation_phase(gtk::PropagationPhase::Capture);
            window.add_controller(controller);
        }
    };
    watch(&toplevels);
    toplevels.connect_items_changed(move |model, _, _, added| {
        if added > 0 {
            watch(model);
        }
    });
}

/// Whether the application is on its way out.
pub(crate) fn quitting() -> bool {
    QUITTING.get()
}

/// Quits without asking (a signal told the process to end): the jobs are
/// cancelled as by the Quit command.
#[cfg(unix)]
pub(crate) fn terminate(window: &LcmdWindow) {
    if !QUITTING.get() {
        proceed(window);
    }
}

/// The Quit command of `window`: quits at once when nothing would be lost,
/// else asks first; Cancel leaves everything open.
pub(crate) fn request(window: &LcmdWindow) {
    if QUITTING.get() || present_question() {
        return;
    }
    let reasons = reasons(window, true);
    if reasons.is_empty() {
        proceed(window);
    } else {
        ask(window, Ending::Quit, &reasons);
    }
}

/// Makes every way of closing `window` ask first when something would be
/// lost. Call before anything else connects to `close-request`: a request that
/// is held back must reach no other handler (they treat the window as closed).
pub(crate) fn guard_close(window: &LcmdWindow) {
    window.connect_close_request(|window| {
        if may_close(window) {
            glib::Propagation::Proceed
        } else {
            glib::Propagation::Stop
        }
    });
}

/// Whether `window` may close now; if not, the question is on screen (or the
/// application is quitting).
pub(crate) fn may_close(window: &LcmdWindow) -> bool {
    if QUITTING.get() {
        return false;
    }
    let last = is_last(window);
    let reasons = reasons(window, last);
    if reasons.is_empty() {
        return true;
    }
    if !present_question() {
        let ending = if last {
            Ending::LastWindow
        } else {
            Ending::Window
        };
        ask(window, ending, &reasons);
    }
    false
}

fn is_last(window: &LcmdWindow) -> bool {
    session_windows::open_windows()
        .iter()
        .all(|other| other == window)
}

fn open_question() -> Option<QuestionDialog> {
    QUESTION
        .with_borrow(|asked| asked.as_ref().and_then(|asked| asked.dialog.upgrade()))
        .filter(|dialog| dialog.root().is_some())
}

/// Jobs were added, ended or changed: an open question about quitting follows
/// them.
pub(crate) fn jobs_changed() {
    crate::window::logout::changed();
    if open_question().is_none() || UPDATE_DUE.replace(true) {
        return;
    }
    // Once whatever ends a job is done, with the jobs it may start.
    glib::idle_add_local_once(update_question);
}

/// A job ended with something the user has not seen (`what`): a quit that
/// waits for its answer does not happen on its own.
pub(crate) fn job_unseen(what: String) {
    QUESTION.with_borrow_mut(|asked| {
        if let Some(asked) = asked.as_mut()
            && !asked.unseen.contains(&what)
        {
            asked.unseen.push(what);
        }
    });
}

/// Says in the open question what is still to lose; when nothing is left, and
/// no job ended with something to see, does what was asked for.
fn update_question() {
    UPDATE_DUE.set(false);
    let Some(dialog) = open_question() else {
        return;
    };
    let Some((window, ending, unseen)) = QUESTION.with_borrow(|asked| {
        let asked = asked.as_ref()?;
        Some((asked.window.upgrade()?, asked.ending, asked.unseen.clone()))
    }) else {
        return;
    };
    // Closing one of several windows leaves the jobs.
    if ending == Ending::Window {
        return;
    }
    let mut body = reasons(&window, true);
    body.extend(unseen);
    if body.is_empty() {
        QUESTION.with_borrow_mut(Option::take);
        dialog.force_close();
        confirmed(&window, ending);
    } else {
        dialog.set_body(&body.join("\n\n"));
    }
}

/// Brings an open question to the front; false when there is none.
fn present_question() -> bool {
    let Some(dialog) = open_question() else {
        return false;
    };
    if let Some(parent) = dialog.root().and_downcast::<gtk::Window>() {
        parent.present();
    }
    true
}

fn ask(window: &LcmdWindow, ending: Ending, reasons: &[String]) {
    let (name, response, heading, label) = if ending == Ending::Window {
        (
            "close-question",
            "close",
            // Translators: heading of the question asked when closing one of several windows would lose changes.
            gettext("Close this window?"),
            gettext("Close"),
        )
    } else {
        (
            "quit-question",
            "quit",
            // Translators: heading of the question the Quit command asks when work or changes would be lost.
            gettext("Quit lcmd?"),
            gettext("Quit"),
        )
    };
    let dialog = QuestionDialog::new(Some(&heading), Some(&reasons.join("\n\n")));
    dialog.set_widget_name(name);
    dialog.add_response("cancel", &gettext("Cancel"));
    dialog.add_response(response, &label);
    dialog.set_response_appearance(response, adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    // Closing the window it is over leaves it: only Escape and Cancel cancel.
    dialog.set_close_elsewhere(present_question);
    // The job's progress window stays above its main window and would cover
    // the question: it goes to the background until Cancel.
    let progress = window.operations().hide_progress();
    let weak = window.downgrade();
    dialog.connect_response(None, move |_, answer| {
        QUESTION.with_borrow_mut(Option::take);
        let Some(window) = weak.upgrade() else {
            return;
        };
        if answer == response {
            confirmed(&window, ending);
        } else if let Some(id) = progress {
            window.operations().restore_progress(id);
        }
    });
    QUESTION.with_borrow_mut(|asked| {
        *asked = Some(Asked {
            dialog: dialog.downgrade(),
            window: window.downgrade(),
            ending,
            unseen: Vec::new(),
        });
    });
    window.present();
    dialog.present(Some(window));
}

/// The user agreed to lose what the question named. Windows may have been
/// opened or closed since it was asked.
fn confirmed(window: &LcmdWindow, ending: Ending) {
    let last = is_last(window);
    if ending == Ending::Quit || (ending == Ending::LastWindow && last) {
        proceed(window);
        return;
    }
    // Once the question is gone: a window with a dialog closes that first.
    let window = window.clone();
    glib::idle_add_local_once(move || {
        // The edits are kept when closing does not happen now: a dialog that
        // appeared meanwhile closes first, and a window that became the last
        // one with jobs running asks again, naming them.
        if window.visible_dialog().is_none()
            && !(is_last(&window) && window.operations().job_count() > 0)
        {
            crate::sync_window::compare_view::discard_unsaved(Some(window.upcast_ref()));
            // Else the closing window asks about it again.
            #[cfg(embedded_terminal)]
            window.stop_terminal();
        }
        window.close();
    });
}

/// What closing would lose, one sentence each: `everything` when the
/// application ends, else only what is shown inside `window`.
pub(super) fn reasons(window: &LcmdWindow, everything: bool) -> Vec<String> {
    let mut reasons = Vec::new();
    let jobs = window.operations().job_count();
    if everything && jobs > 0 {
        reasons.push(
            ngettext(
                "{n} file operation is still running and will be cancelled.",
                "{n} file operations are still running and will be cancelled.",
                u64::try_from(jobs).unwrap_or(u64::MAX),
            )
            .fill(&[("n", &jobs)]),
        );
    }
    #[cfg(embedded_terminal)]
    reasons.extend(terminals(window, everything));
    let within = (!everything).then(|| window.upcast_ref::<gtk::Window>());
    if crate::sync_window::compare_view::has_unsaved(within) {
        reasons.push(gettext("Unsaved changes in compared files will be lost."));
    }
    if everything && has_unapplied() {
        reasons.push(gettext("Unapplied changes to properties will be lost."));
    }
    reasons
}

/// Whether a properties dialog has edits that are not applied. It cannot be
/// closed then; a window closed on its own never gets here with one, as the
/// dialog asks.
fn has_unapplied() -> bool {
    session_windows::open_windows().iter().any(|window| {
        let dialogs = window.dialogs();
        (0..dialogs.n_items())
            .filter_map(|index| dialogs.item(index).and_downcast::<adw::Dialog>())
            .any(|dialog| dialog.widget_name() == "properties-dialog" && !dialog.can_close())
    })
}

/// What a logout would lose, in a few words: the desktop shows only about the
/// first forty characters of the reason (GNOME's dialog), so there are no
/// sentences here. `None` when nothing would be lost.
pub(super) fn summary(window: &LcmdWindow) -> Option<String> {
    let mut parts = Vec::new();
    let mut titles = window.operations().job_titles();
    let jobs = titles.len();
    titles.dedup();
    match titles.as_slice() {
        [] => {}
        // The action itself, such as "Copy".
        [title] => parts.push(title.clone()),
        _ => parts.push(
            // Translators: part of a very short list in the desktop's logout dialog; {n} counts file operations.
            ngettext(
                "{n} task",
                "{n} tasks",
                u64::try_from(jobs).unwrap_or(u64::MAX),
            )
            .fill(&[("n", &jobs)]),
        ),
    }
    #[cfg(embedded_terminal)]
    parts.extend(terminals_summary());
    if crate::sync_window::compare_view::has_unsaved(None) || has_unapplied() {
        // Translators: part of a very short list in the desktop's logout dialog; keep it short.
        parts.push(gettext("unsaved edits"));
    }
    let mut text = parts.join(", ");
    let first = text.chars().next()?;
    text.replace_range(..first.len_utf8(), &first.to_uppercase().to_string());
    Some(text)
}

/// The programs in the terminals, for [`summary`].
#[cfg(embedded_terminal)]
fn terminals_summary() -> Option<String> {
    use lcmd_app::terminal::Running;

    let programs: Vec<Running> = session_windows::open_windows()
        .iter()
        .filter_map(LcmdWindow::terminal_program)
        .collect();
    Some(match programs.as_slice() {
        [] => return None,
        // Translators: part of a very short list in the desktop's logout dialog; {name} is the program that runs in the terminal.
        [Running::Named(name)] => gettext("terminal: {name}").fill(&[("name", name)]),
        // Translators: part of a very short list in the desktop's logout dialog: a program runs in the terminal.
        [Running::Unnamed] => gettext("terminal busy"),
        several => ngettext(
            // Translators: part of a very short list in the desktop's logout dialog; {n} counts terminals in which a program runs.
            "{n} terminal busy",
            "{n} terminals busy",
            u64::try_from(several.len()).unwrap_or(u64::MAX),
        )
        .fill(&[("n", &several.len())]),
    })
}

/// The sentence about the programs that closing the terminals would stop.
#[cfg(embedded_terminal)]
fn terminals(window: &LcmdWindow, everything: bool) -> Option<String> {
    use lcmd_app::terminal::Running;

    let windows = if everything {
        session_windows::open_windows()
    } else {
        vec![window.clone()]
    };
    let programs: Vec<Running> = windows
        .iter()
        .filter_map(LcmdWindow::terminal_program)
        .collect();
    Some(match programs.as_slice() {
        [] => return None,
        // Translators: a line of the question asked before quitting or closing a window; {name} is the name of a program, such as "rsync".
        [Running::Named(name)] => {
            gettext("“{name}” is still running in the terminal and will be stopped.")
                .fill(&[("name", name)])
        }
        // Translators: a line of the question asked before quitting or closing a window.
        [Running::Unnamed] => {
            gettext("A program is still running in the terminal and will be stopped.")
        }
        // Translators: a line of the question asked before quitting; {n} counts the programs, one per terminal; it is used for two or more.
        several => ngettext(
            "{n} program is still running in terminals and will be stopped.",
            "{n} programs are still running in terminals and will be stopped.",
            u64::try_from(several.len()).unwrap_or(u64::MAX),
        )
        .fill(&[("n", &several.len())]),
    })
}

/// Cancels the jobs, waits for them to stop and ends the application.
fn proceed(window: &LcmdWindow) {
    let Some(application) = window.application() else {
        return;
    };
    QUITTING.set(true);
    let operations = std::rc::Rc::clone(window.operations());
    operations.cancel_for_quit();
    JOBS_CANCELLED.set(true);
    // Open dialogs are dismissed, so none waits for an answer.
    for window in session_windows::open_windows() {
        let dialogs = window.dialogs();
        let open: Vec<adw::Dialog> = (0..dialogs.n_items())
            .filter_map(|index| dialogs.item(index).and_downcast())
            .collect();
        for dialog in open {
            dialog.force_close();
        }
    }
    if operations.job_count() == 0 {
        finish(&application);
        return;
    }
    for window in session_windows::open_windows() {
        window.set_sensitive(false);
    }
    let started = Instant::now();
    glib::timeout_add_local(Duration::from_millis(50), move || {
        if operations.job_count() > 0 && started.elapsed() < CANCEL_LIMIT {
            return glib::ControlFlow::Continue;
        }
        finish(&application);
        glib::ControlFlow::Break
    });
}

/// The application ends although nobody was asked: the session ends (a logout
/// that went on despite the inhibitor) or the session manager stops lcmd. The
/// jobs are cancelled as by Quit and waited for, so that they remove their
/// unfinished files. The display may go away any moment, so the main loop does
/// not run meanwhile.
pub(crate) fn stop_jobs_at_shutdown(window: &LcmdWindow) {
    if !JOBS_CANCELLED.replace(false) {
        window.operations().cancel_and_wait(CANCEL_LIMIT);
    }
}

/// Closes the tool windows as their close button would, then quits with the
/// main windows open: the shutdown saves them.
fn finish(application: &gtk::Application) {
    crate::sync_window::compare_view::discard_unsaved(None);
    for tool in gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
        .filter(|window| window.is_visible() && !window.is::<LcmdWindow>())
    {
        tool.close();
    }
    // What closing a main window does besides recording it.
    for window in session_windows::open_windows() {
        crate::viewer::viewer_integration::release_files(&window);
        #[cfg(embedded_terminal)]
        window.save_terminal_height();
    }
    application.quit();
    QUITTING.set(false);
}
