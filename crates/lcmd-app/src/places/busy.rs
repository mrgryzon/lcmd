//! lcmd's question while a drive cannot be unmounted or ejected because
//! programs use it: it names them and offers what `GVfs` offers.
//!
//! `GVfs` asks through the mount operation's `show-processes` signal.
//! `gtk::MountOperation` answers it with a question of its own, which names no
//! program (or "Unknown Application"), so lcmd takes the signal over. The
//! process ids of the signal are a `GArray`, which the Rust bindings cannot
//! read without `unsafe`; the volume monitor of `GVfs` sends the same list to
//! this process over D-Bus just before, and lcmd reads it there. That interface
//! is private to `GVfs`: without it (or for a mount that another part of `GVfs`
//! serves) lcmd looks for the processes in `/proc` itself.
//!
//! Process ids are only shown: nothing here signals a process.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::places::MountRoot;
use lcmd_core::platform::blockers;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;

/// The interface of the signal between the volume monitor process and GIO.
pub(crate) const MONITOR_INTERFACE: &str = "org.gtk.Private.RemoteVolumeMonitor";
/// The signal that carries the process ids of the question.
pub(crate) const MONITOR_SIGNAL: &str = "MountOpShowProcesses";

struct State {
    window: glib::WeakRef<LcmdWindow>,
    name: String,
    paths: Vec<PathBuf>,
    /// The process ids last announced over D-Bus.
    pids: RefCell<Option<Vec<u32>>>,
    dialog: RefCell<Option<QuestionDialog>>,
    /// Counts the questions: a lookup for an older one is dropped.
    round: Cell<u64>,
    /// The operation ended or the user cancelled: nothing more is asked.
    over: Cell<bool>,
    cancelled: Cell<bool>,
}

impl State {
    fn close_dialog(&self) {
        self.round.set(self.round.get() + 1);
        let dialog = self.dialog.take();
        if let Some(dialog) = dialog {
            dialog.force_close();
        }
    }
}

/// The question of one unmount or eject operation.
pub(crate) struct BusyQuestion {
    state: Rc<State>,
    subscription: Option<gio::SignalSubscription>,
}

impl BusyQuestion {
    /// The operation ended: closes the dialog.
    pub(crate) fn finish(&mut self) {
        self.state.over.set(true);
        self.state.close_dialog();
        self.subscription = None;
    }

    /// Whether the user chose to leave the drive as it is.
    pub(crate) fn cancelled(&self) -> bool {
        self.state.cancelled.get()
    }
}

/// The process ids among the arguments of the volume monitor's signal.
fn pids_of(parameters: &glib::Variant) -> Option<Vec<u32>> {
    let pids = (0..parameters.n_children())
        .map(|index| parameters.child_value(index))
        .find(|child| child.type_().as_str() == "ai")?
        .get::<Vec<i32>>()?;
    Some(
        pids.into_iter()
            .filter_map(|pid| u32::try_from(pid).ok())
            .collect(),
    )
}

/// Takes over the `show-processes` signal of `operation`, which unmounts or
/// ejects the drive `name` mounted at `roots`.
pub(crate) fn install(
    operation: &gio::MountOperation,
    window: &LcmdWindow,
    name: &str,
    roots: &[MountRoot],
) -> BusyQuestion {
    let paths = roots
        .iter()
        .filter_map(|root| match root {
            MountRoot::Local(path) => Some(path.clone()),
            MountRoot::Remote(_) => None,
        })
        .collect();
    let state = Rc::new(State {
        window: window.downgrade(),
        name: name.to_owned(),
        paths,
        pids: RefCell::default(),
        dialog: RefCell::default(),
        round: Cell::new(0),
        over: Cell::new(false),
        cancelled: Cell::new(false),
    });

    // The connection GIO's volume monitor uses too, so it gets the signal.
    let subscription = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .ok()
        .map(|bus| {
            let state = Rc::downgrade(&state);
            bus.subscribe_to_signal(
                None,
                Some(MONITOR_INTERFACE),
                Some(MONITOR_SIGNAL),
                None,
                None,
                gio::DBusSignalFlags::NONE,
                move |signal| {
                    if let Some(state) = state.upgrade()
                        && let Some(pids) = pids_of(signal.parameters)
                    {
                        state.pids.replace(Some(pids));
                    }
                },
            )
        });

    let asked = state.clone();
    operation.connect_local("show-processes", false, move |values| {
        let operation = values.first()?.get::<gio::MountOperation>().ok()?;
        // The default handler of gtk::MountOperation shows its own question.
        operation.stop_signal_emission_by_name("show-processes");
        if asked.over.get() {
            return None;
        }
        let choices: Vec<String> = values
            .get(3)
            .and_then(|value| value.get::<glib::StrV>().ok())
            .map(|choices| choices.iter().map(ToString::to_string).collect())
            .unwrap_or_default();
        let state = asked.clone();
        state.round.set(state.round.get() + 1);
        let round = state.round.get();
        // At idle priority: the D-Bus signal with the process ids, already
        // received, is delivered first.
        glib::idle_add_local_once(move || {
            let pids = state.pids.borrow().clone();
            let paths = state.paths.clone();
            glib::spawn_future_local(async move {
                let users = gio::spawn_blocking(move || match pids {
                    Some(pids) if !pids.is_empty() => blockers::named(&pids),
                    _ => blockers::find(&paths),
                })
                .await
                .unwrap_or_default();
                if state.round.get() == round && !state.over.get() {
                    ask(&state, &operation, &users, &choices);
                }
            });
        });
        None
    });

    // GVfs withdraws the question, e.g. when the programs let go of the drive.
    let withdrawn = Rc::downgrade(&state);
    operation.connect_aborted(move |_| {
        if let Some(state) = withdrawn.upgrade() {
            state.close_dialog();
        }
    });

    BusyQuestion {
        state,
        subscription,
    }
}

/// Shows the dialog, or gives the open one the new list.
fn ask(
    state: &Rc<State>,
    operation: &gio::MountOperation,
    users: &[blockers::Blocker],
    choices: &[String],
) {
    let body =
        blockers::describe(users).unwrap_or_else(|| gettext("Another program is using the drive."));
    if let Some(dialog) = state.dialog.borrow().as_ref() {
        dialog.set_body(&body);
        return;
    }
    let Some(window) = state.window.upgrade() else {
        operation.reply(gio::MountOperationResult::Aborted);
        return;
    };
    // Translators: the title of a question; {name} is a drive name.
    let heading = gettext("{name} is in use").fill(&[("name", &state.name)]);
    let dialog = QuestionDialog::new(Some(&heading), Some(&body));
    // GVfs lists Cancel last; its texts come translated.
    let cancel = choices.len().checked_sub(1).filter(|last| *last > 0);
    let cancel_id = cancel.map_or_else(|| "cancel".to_owned(), |index| format!("choice-{index}"));
    let cancel_label = cancel.map_or_else(|| gettext("Cancel"), |index| choices[index].clone());
    let mut responses = vec![(cancel_id.clone(), cancel_label)];
    responses.extend(
        choices
            .iter()
            .enumerate()
            .take(cancel.unwrap_or(choices.len()))
            .map(|(index, label)| (format!("choice-{index}"), label.clone())),
    );
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    dialog.add_capped_responses(
        &responses,
        &cancel_id,
        adw::ResponseAppearance::Destructive,
        &content,
    );
    if content.first_child().is_some() {
        dialog.set_extra_child(Some(&content));
    }
    dialog.set_default_response(Some(&cancel_id));
    dialog.set_close_response(&cancel_id);
    let answered = Rc::downgrade(state);
    let operation = operation.clone();
    dialog.connect_response(None, move |_, response| {
        let Some(state) = answered.upgrade() else {
            return;
        };
        // Taken: the first response of a dialog that is still asked.
        if state.dialog.take().is_none() || state.over.get() {
            return;
        }
        if response == cancel_id {
            state.cancelled.set(true);
            state.over.set(true);
        }
        match response
            .strip_prefix("choice-")
            .and_then(|index| index.parse::<i32>().ok())
        {
            Some(index) => {
                operation.set_choice(index);
                operation.reply(gio::MountOperationResult::Handled);
            }
            None => operation.reply(gio::MountOperationResult::Aborted),
        }
    });
    state.dialog.replace(Some(dialog.clone()));
    dialog.present(Some(&window));
}
