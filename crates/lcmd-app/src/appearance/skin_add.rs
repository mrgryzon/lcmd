//! "Add skin…" and "Remove skin…". The work is
//! `lcmd_core::appearance::skin::install`, run on a worker thread; here are the
//! questions. Text that comes from a skin is only ever put into labels, which
//! do not read markup.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::CancelToken;
use lcmd_core::appearance::skin;
use lcmd_core::appearance::skin::install::{self, AddError, Existing, Staged, Summary};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::appearance::skins;
use crate::dialogs::question_dialog::{QuestionDialog, wrapping_check};
use crate::i18n::{Fill, gettext, ngettext};
use crate::window::LcmdWindow;

/// How long reading may take before it says so.
const SLOW: Duration = Duration::from_millis(300);

/// Called after your skins changed, until it returns false.
type Listener = Rc<dyn Fn() -> bool>;

thread_local! {
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(Vec::new()) };
}

#[cfg(test)]
thread_local! {
    /// What the file chooser gives in tests.
    pub(crate) static TEST_SOURCE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    /// Holds the worker of the next reading until the test sends; a dropped
    /// sender makes it panic.
    pub(crate) static TEST_HOLD: RefCell<Option<std::sync::mpsc::Receiver<()>>> =
        const { RefCell::new(None) };
    /// The readings that have ended.
    pub(crate) static TEST_READS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub(crate) fn on_list_change(listener: impl Fn() -> bool + 'static) {
    LISTENERS.with(|listeners| listeners.borrow_mut().push(Rc::new(listener)));
}

fn list_changed() {
    let listeners = LISTENERS.with(|listeners| listeners.borrow().clone());
    let gone: Vec<Listener> = listeners.into_iter().filter(|known| !known()).collect();
    LISTENERS.with(|listeners| {
        listeners
            .borrow_mut()
            .retain(|known| !gone.iter().any(|gone| Rc::ptr_eq(known, gone)));
    });
}

/// Asks whether the skin is in an archive or in a folder, then adds it.
pub(crate) fn add_skin(window: &LcmdWindow) {
    let dialog = QuestionDialog::new(
        Some(&gettext("Add a skin")),
        Some(&gettext(
            "A skin is added from a folder, or from a ZIP or TAR archive, also a compressed one.",
        )),
    );
    dialog.set_widget_name("skin-add-source");
    dialog.add_responses(&[
        ("cancel", &gettext("Cancel")),
        ("folder", &gettext("Choose folder…")),
        ("archive", &gettext("Choose archive…")),
    ]);
    dialog.set_response_appearance("archive", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("archive"));
    dialog.set_close_response("cancel");
    let weak = window.downgrade();
    dialog.connect_response(None, move |_, response| {
        if let Some(window) = weak.upgrade()
            && response != "cancel"
        {
            choose(&window, response == "folder");
        }
    });
    dialog.present(Some(window));
}

fn choose(window: &LcmdWindow, folder: bool) {
    #[cfg(test)]
    if let Some(path) = TEST_SOURCE.with(|source| source.borrow().clone()) {
        read(window, path);
        return;
    }
    let chooser = gtk::FileDialog::builder()
        .title(gettext("Add a skin"))
        .modal(true)
        .build();
    let weak = window.downgrade();
    let done = move |result: Result<gio::File, glib::Error>| {
        if let Some(window) = weak.upgrade() {
            picked(&window, result);
        }
    };
    if folder {
        chooser.select_folder(Some(window), None::<&gio::Cancellable>, done);
    } else {
        let filter = gtk::FileFilter::new();
        // Translators: the kind of files the chooser for a skin shows.
        filter.set_name(Some(&gettext("Archives")));
        for suffix in [
            "zip", "tar", "tar.gz", "tgz", "tar.bz2", "tbz2", "tar.xz", "txz", "tar.zst",
        ] {
            filter.add_suffix(suffix);
        }
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        chooser.set_filters(Some(&filters));
        chooser.open(Some(window), None::<&gio::Cancellable>, done);
    }
}

/// What the file chooser gave.
pub(crate) fn picked(window: &LcmdWindow, result: Result<gio::File, glib::Error>) {
    let reason = match result {
        // The portal gives a path for the files of other places, too.
        Ok(file) => match file.path() {
            Some(path) => return read(window, path),
            None => gettext("What you chose has no path on this computer."),
        },
        Err(error) if error.matches(gtk::DialogError::Dismissed) => return,
        Err(error) => error.message().to_owned(),
    };
    notice(window, &gettext("Could not add the skin"), &reason);
}

/// A worker thread that ended in a panic.
fn broke(window: &LcmdWindow, heading: &str) {
    notice(
        window,
        heading,
        &gettext("The work stopped unexpectedly. This is an error in lcmd."),
    );
}

/// Reads and checks the skin in `source` on a worker thread, then asks.
pub(crate) fn read(window: &LcmdWindow, source: PathBuf) {
    let folder = skins::folder(window);
    let builtins = skins::builtins();
    let cancel = CancelToken::default();
    let waiting = QuestionDialog::new(Some(&gettext("Reading the skin")), None);
    waiting.set_widget_name("skin-add-reading");
    waiting.add_response("cancel", &gettext("Cancel"));
    waiting.set_close_response("cancel");
    let token = cancel.clone();
    waiting.connect_response(None, move |_, _| token.cancel());
    // The timer that shows the question, until it has run.
    let timer = Rc::new(RefCell::new(None::<glib::SourceId>));
    let id = glib::timeout_add_local_once(SLOW, {
        let timer = Rc::clone(&timer);
        let waiting = waiting.clone();
        let weak = window.downgrade();
        move || {
            timer.borrow_mut().take();
            if let Some(window) = weak.upgrade() {
                waiting.present(Some(&window));
            }
        }
    });
    timer.replace(Some(id));
    let weak = window.downgrade();
    #[cfg(test)]
    let hold = TEST_HOLD.with(|hold| hold.borrow_mut().take());
    glib::spawn_future_local(async move {
        let token = cancel.clone();
        let result = gio::spawn_blocking(move || {
            #[cfg(test)]
            if let Some(hold) = hold {
                hold.recv().expect("the test releases the worker");
            }
            install::prepare(&source, &folder, builtins, &token)
        })
        .await;
        #[cfg(test)]
        TEST_READS.with(|reads| reads.set(reads.get() + 1));
        let pending = timer.borrow_mut().take();
        if let Some(pending) = pending {
            pending.remove();
        } else if waiting.parent().is_some() {
            waiting.force_close();
        }
        let Some(window) = weak.upgrade() else {
            return;
        };
        match result {
            // Cancelled while it was finishing: dropping it removes it.
            _ if cancel.is_cancelled() => {}
            Ok(Ok(staged)) => confirm(&window, staged),
            Ok(Err(error)) => failed(&window, &gettext("Could not add the skin"), &error),
            Err(_) => broke(&window, &gettext("Could not add the skin")),
        }
    });
}

fn failed(window: &LcmdWindow, heading: &str, error: &AddError) {
    notice(window, heading, &error.message());
}

/// A message with one button.
fn notice(window: &LcmdWindow, heading: &str, body: &str) {
    let dialog = QuestionDialog::new(Some(heading), Some(body));
    dialog.set_widget_name("skin-notice");
    dialog.add_response("close", &gettext("Close"));
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    dialog.present(Some(window));
}

/// What the question about a skin says, one paragraph each.
pub(crate) fn summary_lines(summary: &Summary, exists: bool) -> Vec<String> {
    let mut lines = vec![match (summary.light, summary.dark) {
        (true, true) => gettext("Colors for light and dark."),
        (true, false) => gettext("Colors for light only."),
        (false, true) => gettext("Colors for dark only."),
        (false, false) => gettext("No colors of its own."),
    }];
    if summary.pictures > 0 {
        // Translators: {count} is a number of pictures in a skin.
        lines.push(gettext("Pictures: {count}").fill(&[("count", &summary.pictures)]));
    }
    if summary.icons > 0 {
        // Translators: {count} is a number of icons in a skin.
        lines.push(gettext("Icons: {count}").fill(&[("count", &summary.icons)]));
    }
    if summary.style_sheet {
        lines.push(gettext("It has a style sheet (skin.css)."));
    }
    if summary.left_out_count > 0 {
        let mut files = summary.left_out.join(", ");
        let more = summary.left_out_count - summary.left_out.len();
        if more > 0 {
            // Translators: {files} is a list of file names, {count} how many
            // more there are.
            files = ngettext(
                "{files} and {count} more",
                "{files} and {count} more",
                u64::try_from(more).unwrap_or(u64::MAX),
            )
            .fill(&[("files", &files), ("count", &more)]);
        }
        // Translators: {files} is a list of file names.
        lines.push(gettext("Left out: {files}").fill(&[("files", &files)]));
    }
    if !summary.problems.is_empty() {
        let mut text = gettext("Problems:");
        for problem in &summary.problems {
            text.push('\n');
            text.push_str(problem);
        }
        lines.push(text);
    }
    if exists {
        lines.push(gettext(
            "You already have a skin of this name. Replacing it removes the old one.",
        ));
    }
    lines
}

fn confirm(window: &LcmdWindow, staged: Staged) {
    let name = staged.summary.name.clone();
    let exists = staged.same_name.is_some();
    let dialog = QuestionDialog::new(
        // Translators: {name} is the name of a skin.
        Some(&gettext("Add the skin \u{201c}{name}\u{201d}?").fill(&[("name", &name)])),
        None,
    );
    dialog.set_widget_name("skin-add-confirm");
    let text = gtk::Box::new(gtk::Orientation::Vertical, 12);
    for line in summary_lines(&staged.summary, exists) {
        let label = gtk::Label::new(Some(&line));
        label.set_xalign(0.0);
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        text.append(&label);
    }
    let use_now = wrapping_check(&gettext("Use it now"));
    use_now.set_active(true);
    text.append(&use_now);
    dialog.set_extra_child(Some(&text));
    dialog.add_response("cancel", &gettext("Cancel"));
    if exists {
        dialog.add_response("keep", &gettext("Keep both"));
        dialog.add_response("replace", &gettext("Replace"));
        dialog.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("keep"));
    } else {
        dialog.add_response("add", &gettext("Add"));
        dialog.set_response_appearance("add", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("add"));
    }
    dialog.set_close_response("cancel");
    // Until it is answered; then installed, or dropped and so removed.
    let staged = RefCell::new(Some(staged));
    let weak = window.downgrade();
    dialog.connect_response(None, move |_, response| {
        let staged = staged.borrow_mut().take();
        let existing = match response {
            "add" | "keep" => Existing::KeepBoth,
            "replace" => Existing::Replace,
            _ => return,
        };
        if let (Some(window), Some(staged)) = (weak.upgrade(), staged) {
            add(&window, staged, existing, use_now.is_active());
        }
    });
    dialog.present(Some(window));
}

fn add(window: &LcmdWindow, staged: Staged, existing: Existing, use_now: bool) {
    let name = staged.summary.name.clone();
    let weak = window.downgrade();
    glib::spawn_future_local(async move {
        let result = gio::spawn_blocking(move || staged.install(existing)).await;
        let Some(window) = weak.upgrade() else {
            return;
        };
        match result {
            Ok(Ok(id)) => {
                list_changed();
                if window.config_snapshot().appearance.skin == id {
                    // Its files were exchanged under the watch.
                    skins::reread();
                } else if use_now {
                    use_skin(&window, &id);
                } else {
                    window.notify(crate::window::notice::Notice::new(
                        // Translators: {name} is the name of a skin.
                        gettext("\u{201c}{name}\u{201d} was added").fill(&[("name", &name)]),
                    ));
                }
            }
            Ok(Err(error)) => failed(&window, &gettext("Could not add the skin"), &error),
            Err(_) => broke(&window, &gettext("Could not add the skin")),
        }
    });
}

fn use_skin(window: &LcmdWindow, id: &str) {
    if let Err(error) = window.save_config_setting("appearance.skin", &id) {
        window.show_setting_error(&error);
    }
    list_changed();
}

/// Your own skins: folder name and shown name.
pub(crate) fn custom(window: &LcmdWindow) -> Vec<(String, String)> {
    skin::custom_skins(&skins::folder(window), skins::builtins())
}

/// Asks which of your skins to remove.
pub(crate) fn remove_skin(window: &LcmdWindow) {
    let choices = custom(window);
    if choices.is_empty() {
        notice(
            window,
            &gettext("Remove a skin"),
            &gettext("You have no skins of your own. The built-in ones cannot be removed."),
        );
        return;
    }
    let config = window.config_snapshot();
    let use_trash = config.general.use_trash;
    let body = if use_trash {
        gettext("The folder of the skin is moved to the trash.")
    } else {
        gettext("The folder of the skin is deleted. This cannot be undone.")
    };
    let dialog = QuestionDialog::new(Some(&gettext("Remove a skin")), Some(&body));
    dialog.set_widget_name("skin-remove");
    let labels: Vec<&str> = choices.iter().map(|(_, name)| name.as_str()).collect();
    let list = gtk::DropDown::from_strings(&labels);
    list.set_widget_name("skin-remove-choice");
    crate::a11y::label(&list, &gettext("Skin"));
    let current = choices
        .iter()
        .position(|(id, _)| *id == config.appearance.skin)
        .and_then(|index| u32::try_from(index).ok());
    list.set_selected(current.unwrap_or(0));
    dialog.set_extra_child(Some(&list));
    dialog.add_responses(&[
        ("cancel", &gettext("Cancel")),
        ("remove", &gettext("Remove")),
    ]);
    dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let weak = window.downgrade();
    dialog.connect_response(None, move |_, response| {
        if let Some(window) = weak.upgrade()
            && response == "remove"
            && let Some((id, _)) = choices.get(list.selected() as usize)
        {
            remove(&window, id.clone(), use_trash);
        }
    });
    dialog.present(Some(window));
}

fn remove(window: &LcmdWindow, id: String, use_trash: bool) {
    let folder: PathBuf = skins::folder(window);
    let builtins = skins::builtins();
    let weak = window.downgrade();
    glib::spawn_future_local(async move {
        let removed = id.clone();
        let result =
            gio::spawn_blocking(move || remove_on_worker(&folder, &removed, builtins, use_trash))
                .await;
        let Some(window) = weak.upgrade() else {
            return;
        };
        match result {
            Ok(Ok(())) => {
                if window.config_snapshot().appearance.skin == id {
                    use_skin(&window, skin::DESKTOP);
                } else {
                    list_changed();
                }
            }
            Ok(Err(error)) => failed(&window, &gettext("Could not remove the skin"), &error),
            Err(_) => broke(&window, &gettext("Could not remove the skin")),
        }
    });
}

fn remove_on_worker(
    folder: &Path,
    id: &str,
    builtins: &[skin::Builtin],
    use_trash: bool,
) -> Result<(), AddError> {
    install::remove(folder, id, builtins, use_trash, &lcmd_gio::GioPlatform)
}
