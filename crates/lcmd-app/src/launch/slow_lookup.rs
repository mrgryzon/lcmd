//! Looking at a file or folder before something is started there, off the main
//! thread: it may be on a share of a computer that is off, or on a mount that
//! does not answer, and the window goes on answering meanwhile.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use libadwaita as adw;

use crate::i18n::{Fill, gettext};
use crate::places::navigation::{LOCAL_ANSWER, answer_within};
use crate::window::LcmdWindow;

thread_local! {
    /// What is being waited for or started, per window.
    static PENDING: RefCell<HashSet<(u32, String)>> = RefCell::default();
}

/// Held while something is under way, so that asking for it again does nothing.
pub(crate) struct Pending((u32, String));

impl Pending {
    /// `None` when `what` is under way in `window` already.
    pub(crate) fn claim(window: &LcmdWindow, what: String) -> Option<Self> {
        let key = (window.id(), what);
        PENDING
            .with_borrow_mut(|pending| pending.insert(key.clone()))
            .then_some(Self(key))
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        PENDING.with_borrow_mut(|pending| pending.remove(&self.0));
    }
}

#[derive(Default)]
struct Wait {
    cancelled: Cell<bool>,
    toast: RefCell<Option<adw::Toast>>,
    pending: RefCell<Option<Pending>>,
}

/// Runs `look` on a worker thread and then `then` with its answer. A disk
/// answers before this returns. While a slower one is waited for, a toast
/// `title` shows with Cancel, after which `then` is never run; it is not run
/// either once the window is gone. With `what`, a second call for the same
/// thing does nothing while the first is waited for.
pub(crate) fn after_lookup<T: Send + 'static>(
    window: &LcmdWindow,
    what: Option<String>,
    title: &str,
    look: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(&LcmdWindow, T) + 'static,
) {
    let wait: Rc<Wait> = Rc::default();
    if let Some(what) = what {
        let Some(pending) = Pending::claim(window, what) else {
            return;
        };
        wait.pending.replace(Some(pending));
    }
    let finished = Rc::clone(&wait);
    let weak = window.downgrade();
    let answered = answer_within(
        LOCAL_ANSWER,
        move || {
            crate::operations::destination::held();
            look()
        },
        move |found| {
            if let Some(toast) = finished.toast.take() {
                toast.dismiss();
            }
            if finished.cancelled.get() {
                return;
            }
            // `then` may ask for the same thing again.
            drop(finished.pending.take());
            if let Some(window) = weak.upgrade() {
                then(&window, found);
            }
        },
    );
    if answered {
        return;
    }
    let toast = adw::Toast::new(title);
    toast.set_use_markup(false);
    toast.set_timeout(0);
    toast.set_priority(adw::ToastPriority::High);
    toast.set_button_label(Some(&gettext("Cancel")));
    let cancelled = Rc::downgrade(&wait);
    toast.connect_button_clicked(move |_| {
        if let Some(wait) = cancelled.upgrade() {
            wait.cancelled.set(true);
            drop(wait.pending.take());
        }
    });
    window.add_toast(toast.clone());
    wait.toast.replace(Some(toast));
}

/// [`after_lookup`] before `name` is started: `paths` are the program (when
/// named by a path) and the files it is given. Starting reports what is wrong
/// with them; this only waits until they answer.
pub(crate) fn before_start(
    window: &LcmdWindow,
    name: &str,
    paths: Vec<PathBuf>,
    then: impl FnOnce(&LcmdWindow) + 'static,
) {
    // Translators: {title} is the name of a program, command or file that is being started.
    let title = gettext("Starting {title}…").fill(&[("title", &name)]);
    let what = format!("start {name} {paths:?}");
    after_lookup(
        window,
        Some(what),
        &title,
        move || {
            for path in paths.iter().filter(|path| path.is_absolute()) {
                let _ = std::fs::metadata(path);
            }
        },
        move |window, ()| then(window),
    );
}
