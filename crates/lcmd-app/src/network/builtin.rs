//! What the built-in clients (SFTP in [`crate::network::sftp`], FTP and FTPS
//! in [`crate::network::ftp`]) share: the registries that route their schemes,
//! and the questions a connecting client asks on its worker thread, answered
//! by dialogs on the main loop.

use std::sync::{Arc, Mutex, PoisonError, Weak};

use gtk::prelude::*;
use lcmd_core::{CancelToken, VfsRegistry};
use libadwaita::prelude::*;

use crate::dialogs::question_dialog::QuestionDialog;

/// The registries of the application, to follow the settings live.
static REGISTRIES: Mutex<Vec<Weak<VfsRegistry>>> = Mutex::new(Vec::new());

/// Remembers `registry` for [`registries`].
pub(crate) fn remember_registry(registry: &Arc<VfsRegistry>) {
    let mut registries = REGISTRIES.lock().unwrap_or_else(PoisonError::into_inner);
    registries.retain(|registry| registry.strong_count() > 0);
    if !registries
        .iter()
        .any(|known| known.upgrade().is_some_and(|k| Arc::ptr_eq(&k, registry)))
    {
        registries.push(Arc::downgrade(registry));
    }
}

/// Every registry that is in use.
pub(crate) fn registries() -> Vec<Arc<VfsRegistry>> {
    REGISTRIES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter_map(Weak::upgrade)
        .collect()
}

/// Whether a built-in client serves the address `uri` now.
pub(crate) fn handles(uri: &str) -> bool {
    crate::network::sftp::handles(uri) || crate::network::ftp::handles(uri)
}

/// Whether the built-in client of `uri` has an open connection to its server.
pub(crate) async fn is_connected(uri: &str) -> bool {
    if crate::network::ftp::handles(uri) {
        crate::network::ftp::is_connected(uri)
    } else {
        crate::network::sftp::is_connected(uri).await
    }
}

/// One question of a client, waiting for its answer.
struct Request<P, A> {
    prompt: P,
    reply: std::sync::mpsc::Sender<A>,
}

/// Hands a client's questions to the main loop and waits for the answer.
pub(crate) struct ChannelPrompter<P, A> {
    sender: async_channel::Sender<Request<P, A>>,
}

impl<P, A> ChannelPrompter<P, A> {
    /// The answer to `prompt`; `None` when nobody answers any more.
    pub(crate) fn request(&self, prompt: P) -> Option<A> {
        let (reply, answer) = std::sync::mpsc::channel();
        self.sender.send_blocking(Request { prompt, reply }).ok()?;
        answer.recv().ok()
    }
}

/// Runs `connect` on a worker thread, answering its questions with `answer`;
/// cancelling `cancel` cancels its token. `None`: the thread failed.
pub(crate) async fn run_with_questions<P, A, R, F>(
    cancel: &gio::Cancellable,
    answer: impl AsyncFn(P) -> A + 'static,
    connect: F,
) -> Option<R>
where
    P: Send + 'static,
    A: Send + 'static,
    R: Send + 'static,
    F: FnOnce(Arc<ChannelPrompter<P, A>>, &CancelToken) -> R + Send + 'static,
{
    let (sender, receiver) = async_channel::unbounded::<Request<P, A>>();
    let prompter = Arc::new(ChannelPrompter { sender });
    let token = CancelToken::default();
    let cancelled = {
        let token = token.clone();
        cancel.connect_cancelled_local(move |_| token.cancel())
    };
    if cancel.is_cancelled() {
        token.cancel();
    }
    let serving = {
        let receiver = receiver.clone();
        glib::spawn_future_local(async move {
            while let Ok(request) = receiver.recv().await {
                let answer = answer(request.prompt).await;
                let _ = request.reply.send(answer);
            }
        })
    };
    let result = gio::spawn_blocking(move || connect(prompter, &token)).await;
    // A client keeps its prompter for later: those questions are refused.
    receiver.close();
    serving.abort();
    if let Some(handler) = cancelled {
        cancel.disconnect_cancelled(handler);
    }
    result.ok()
}

/// Shows `dialog` over `parent` and waits for its response; a cancelled
/// connection (`cancel`) closes it with `cancel_id`.
pub(crate) async fn respond(
    parent: &gtk::Widget,
    cancel: &gio::Cancellable,
    dialog: &QuestionDialog,
    cancel_id: &str,
    focus: Option<&gtk::Widget>,
) -> String {
    let (sender, receiver) = async_channel::bounded(1);
    dialog.connect_response(None, move |_, response| {
        let _ = sender.try_send(response.to_owned());
    });
    let weak = dialog.downgrade();
    let id = cancel_id.to_owned();
    let handler = cancel.connect_cancelled_local(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.respond(&id);
        }
    });
    if let Some(focus) = focus {
        crate::dialogs::dialog_defaults::initial_focus(dialog, focus);
    }
    dialog.present(Some(parent));
    let response = receiver
        .recv()
        .await
        .unwrap_or_else(|_| cancel_id.to_owned());
    if let Some(handler) = handler {
        cancel.disconnect_cancelled(handler);
    }
    response
}
