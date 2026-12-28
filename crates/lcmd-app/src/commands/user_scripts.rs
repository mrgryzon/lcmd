//! User commands of kind `script`: a Rhai script run on a worker thread
//! (`lcmd_core::script::user`).
//!
//! The script gets the panels as they are when it starts. What it does
//! arrives here as effects (in order) and questions (the script waits for
//! the answer), and is carried out as the user's own actions: panel changes
//! as `Msg`s, copy, move and delete through the operations with their
//! dialogs, jobs and undo, commands through their window actions. One script
//! runs per window at a time; after a second a toast shows that it runs, with
//! Cancel, which also gives up a destination that does not answer. Errors
//! name the command, the line and the column.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use glib::prelude::*;
use gtk::prelude::*;
use lcmd_core::script::ScriptError;
use lcmd_core::script::user::{
    Answer, Question, RunOptions, ScriptContext, ScriptEffect, ScriptHost, UserScript,
};
use lcmd_core::{CancelToken, Location, UserCommandConfig, UserCommandKind};
use libadwaita as adw;

use super::user_command_ui;
use super::user_commands::{failed, user_shell};
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;
use crate::window::notice::Notice;

/// After this long a running script shows its toast with Cancel.
const PROGRESS_DELAY: Duration = Duration::from_secs(1);
/// How often a waiting question looks at Cancel.
const ANSWER_POLL: Duration = Duration::from_millis(50);

thread_local! {
    /// The windows (by id) that run a script now.
    static RUNNING: RefCell<HashSet<u32>> = RefCell::default();
}

#[cfg(test)]
thread_local! {
    /// How the last script ended: `None` while one runs.
    pub(crate) static LAST_OUTCOME: RefCell<Option<Result<(), String>>> = const { RefCell::new(None) };
}

/// What the script's thread sends to the window.
enum Request {
    Effect(ScriptEffect),
    Ask(Question, mpsc::Sender<Option<Answer>>),
    Done(Result<(), ScriptError>),
}

/// The window side of a script, used from its thread.
struct Host {
    sender: async_channel::Sender<Request>,
}

impl ScriptHost for Host {
    fn effect(&self, effect: ScriptEffect) {
        let _ = self.sender.send_blocking(Request::Effect(effect));
    }

    fn ask(&self, question: Question, cancel: &CancelToken) -> Option<Answer> {
        let (reply, answer) = mpsc::channel();
        self.sender
            .send_blocking(Request::Ask(question, reply))
            .ok()?;
        loop {
            if cancel.is_cancelled() {
                return None;
            }
            match answer.recv_timeout(ANSWER_POLL) {
                Ok(answer) => return answer,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            }
        }
    }
}

/// The panels as the script sees them: the cursor is the row the user sees.
fn context(window: &LcmdWindow) -> ScriptContext {
    let mut context = window.with_state(ScriptContext::from_state);
    let side = window.active();
    context.active.cursor = window.panel(side).selected_entry();
    context.other.cursor = window.panel(side.other()).selected_entry();
    context.administrator = window.registry().is_elevated();
    context
}

fn options(window: &LcmdWindow, command: &UserCommandConfig) -> RunOptions {
    let config = window.config_snapshot();
    RunOptions {
        confirm_programs: command.confirm,
        working_folder: command.working_folder,
        folder: command.folder.trim().to_owned(),
        shell: user_shell(&config),
        formatter: Arc::clone(crate::panel::custom_columns::engine().time_formatter()),
        ..RunOptions::default()
    }
}

/// Runs the script of `command`; `test` for "Test run" of the command form.
pub(crate) fn run(window: &LcmdWindow, command: &UserCommandConfig, test: bool) {
    debug_assert_eq!(command.kind, UserCommandKind::Script);
    let script = match UserScript::compile(&command.script) {
        Ok(script) => script,
        Err(error) => {
            failed(window, command, &error.to_string());
            return;
        }
    };
    let id = window.id();
    if RUNNING.with_borrow(|running| running.contains(&id)) {
        failed(
            window,
            command,
            &gettext("another script is running in this window"),
        );
        return;
    }
    RUNNING.with_borrow_mut(|running| running.insert(id));
    #[cfg(test)]
    LAST_OUTCOME.with_borrow_mut(|outcome| *outcome = None);

    let cancel = CancelToken::default();
    let (sender, requests) = async_channel::unbounded();
    let host = Arc::new(Host {
        sender: sender.clone(),
    });
    let context = context(window);
    let options = options(window, command);
    let worker_cancel = cancel.clone();
    let spawned = std::thread::Builder::new()
        .name("lcmd-user-script".into())
        .spawn(move || {
            let result = script.run(context, host, options, worker_cancel);
            let _ = sender.send_blocking(Request::Done(result));
        });
    if let Err(error) = spawned {
        RUNNING.with_borrow_mut(|running| running.remove(&id));
        failed(window, command, &error.to_string());
        return;
    }

    let finished = Rc::new(Cell::new(false));
    let toast: Rc<RefCell<Option<adw::Toast>>> = Rc::default();
    {
        let weak = window.downgrade();
        let finished = finished.clone();
        let toast = toast.clone();
        let cancel = cancel.clone();
        let title = command.display_title().to_owned();
        glib::timeout_add_local_once(PROGRESS_DELAY, move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            if finished.get() {
                return;
            }
            // Translators: {title} is the name of a user command whose script runs.
            let shown = adw::Toast::new(&gettext("Running {title}…").fill(&[("title", &title)]));
            shown.set_use_markup(false);
            shown.set_timeout(0);
            shown.set_priority(adw::ToastPriority::High);
            shown.set_button_label(Some(&gettext("Cancel")));
            shown.connect_button_clicked(move |_| cancel.cancel());
            window.add_toast(shown.clone());
            *toast.borrow_mut() = Some(shown);
        });
    }

    let weak = window.downgrade();
    let command = command.clone();
    glib::spawn_future_local(async move {
        while let Ok(request) = requests.recv().await {
            let Some(window) = weak.upgrade() else {
                cancel.cancel();
                break;
            };
            match request {
                Request::Effect(effect) if !cancel.is_cancelled() => {
                    // The next effects wait for the answer, so that the
                    // script's jobs are queued in its order.
                    let Some(is_dir) = destination_is_dir(&effect, &cancel).await else {
                        continue;
                    };
                    let Some(window) = weak.upgrade() else {
                        break;
                    };
                    apply(&window, &command, effect, is_dir);
                }
                Request::Effect(_) => {}
                Request::Ask(question, reply) => ask(&window, &command, question, reply),
                Request::Done(result) => {
                    // Cancel while the last effects waited for a destination.
                    let result = match result {
                        Ok(()) if cancel.is_cancelled() => Err(ScriptError::Cancelled),
                        result => result,
                    };
                    finished.set(true);
                    RUNNING.with_borrow_mut(|running| running.remove(&id));
                    if let Some(toast) = toast.borrow_mut().take() {
                        toast.dismiss();
                    }
                    ended(&window, &command, result, test);
                    break;
                }
            }
        }
    });
}

fn ended(
    window: &LcmdWindow,
    command: &UserCommandConfig,
    result: Result<(), ScriptError>,
    test: bool,
) {
    #[cfg(test)]
    LAST_OUTCOME.with_borrow_mut(|outcome| {
        *outcome = Some(result.clone().map_err(|error| error.to_string()));
    });
    match result {
        Ok(()) if test => super::user_commands::finished(window, command),
        Ok(()) => {}
        Err(ScriptError::Cancelled) => window.notify(Notice::new(
            // Translators: {title} is the name of a user command.
            gettext("{title} was cancelled").fill(&[("title", &command.display_title())]),
        )),
        Err(error) => failed(window, command, &error.to_string()),
    }
}

/// Whether the destination of a copy or move that no panel shows is a folder,
/// looked up off the main thread: it may be on a computer that is off. False
/// for any other effect; `None` when Cancel came first.
async fn destination_is_dir(effect: &ScriptEffect, cancel: &CancelToken) -> Option<bool> {
    let ScriptEffect::Transfer {
        side: None,
        destination: Location::Local(path),
        ..
    } = effect
    else {
        return Some(false);
    };
    let (sender, answer) = async_channel::bounded(1);
    let path = path.clone();
    gio::spawn_blocking(move || {
        crate::operations::destination::held();
        // Nobody left to tell after Cancel.
        let _ = sender.send_blocking(path.is_dir());
    });
    while !cancel.is_cancelled() {
        if let Ok(found) = glib::future_with_timeout(ANSWER_POLL, answer.recv()).await {
            return found.ok().filter(|_| !cancel.is_cancelled());
        }
    }
    None
}

/// Carries out one effect as the user's own action; `is_dir` is the answer of
/// [`destination_is_dir`].
fn apply(window: &LcmdWindow, command: &UserCommandConfig, effect: ScriptEffect, is_dir: bool) {
    match effect {
        ScriptEffect::Clipboard(text) => window.clipboard().set_text(&text),
        ScriptEffect::Message(text) => window.notify(Notice::new(text).high()),
        ScriptEffect::Transfer {
            side,
            sources,
            destination,
            moving,
        } => window
            .operations()
            .transfer_to(sources, destination, moving, side, is_dir),
        ScriptEffect::Delete {
            side,
            entries,
            permanent,
        } => window.operations().delete_entries(side, entries, permanent),
        ScriptEffect::RunCommand(id) => run_command(window, command, &id),
        panel_change => {
            for msg in window.with_state(|state| panel_change.to_msgs(state)) {
                window.dispatch(msg);
            }
        }
    }
}

/// Runs the command `id` as the palette does.
fn run_command(window: &LcmdWindow, command: &UserCommandConfig, id: &str) {
    let Some(target) = lcmd_app::command_surfaces::lookup(id) else {
        failed(
            window,
            command,
            // Translators: {id} is the id of a command the script asked for.
            &gettext("there is no command {id}").fill(&[("id", &id)]),
        );
        return;
    };
    let parameter = target.target_variant();
    gio::prelude::ActionGroupExt::activate_action(window, target.action(), parameter.as_ref());
}

/// Asks `question` and sends the answer (`None` when the dialog closes
/// without one).
fn ask(
    window: &LcmdWindow,
    command: &UserCommandConfig,
    question: Question,
    reply: mpsc::Sender<Option<Answer>>,
) {
    let title = command.display_title().to_owned();
    match question {
        Question::Text { prompt, default } => {
            user_command_ui::ask_text(window, &title, &prompt, &default, move |text| {
                let _ = reply.send(text.map(Answer::Text));
            });
        }
        Question::Choice { prompt, options } => {
            user_command_ui::choose(window, &title, &prompt, &options, move |index| {
                let _ = reply.send(index.map(Answer::Choice));
            });
        }
        Question::YesNo { question } => {
            user_command_ui::yes_no(window, &question, move |yes| {
                let _ = reply.send(Some(if yes { Answer::Yes } else { Answer::No }));
            });
        }
        Question::RunProgram { line } => {
            user_command_ui::confirm_program(window, &title, &line, move |answer| {
                let _ = reply.send(Some(answer));
            });
        }
    }
}
