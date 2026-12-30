//! The check for new releases, on Windows only: elsewhere the package of the
//! system updates lcmd. It tells and links; it downloads and installs nothing.
//!
//! The automatic check (`updates.check_automatically`) comes a while after the
//! start and then once a day; the time of the last one is kept in
//! `state.toml`. It says nothing unless there is a new version, and that once.
//! "Check for updates…" always answers. What the answer of GitHub means is in
//! [`lcmd_core::updates`], the request in [`lcmd_cloud::releases`].

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gtk::prelude::*;
use lcmd_core::UpdateChannel;
use lcmd_core::updates::{self, CheckError, Release};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;
use crate::window::notice::Notice;

/// From the start to the first look, and between looks whether a check is due.
const FIRST_AFTER: Duration = Duration::from_secs(60);
const LOOK_EVERY: Duration = Duration::from_hours(1);
/// The widget name of the dialog that answers the command.
pub(crate) const DIALOG_NAME: &str = "update-dialog";

thread_local! {
    static SCHEDULED: Cell<bool> = const { Cell::new(false) };
    /// The command has asked and waits for the answer.
    static ASKING: Cell<bool> = const { Cell::new(false) };
}

/// Starts the automatic check of the application, once. Where lcmd does not
/// look for updates this does nothing.
pub(crate) fn schedule(application: &adw::Application) {
    schedule_after(application, FIRST_AFTER, LOOK_EVERY);
}

pub(crate) fn schedule_after(application: &adw::Application, first: Duration, every: Duration) {
    if !lcmd_app::command_surfaces::update_check_offered() || SCHEDULED.replace(true) {
        return;
    }
    let weak = application.downgrade();
    glib::timeout_add_local_once(first, move || {
        let Some(application) = weak.upgrade() else {
            return;
        };
        check_if_due(&application);
        let weak = application.downgrade();
        glib::timeout_add_local(every, move || match weak.upgrade() {
            Some(application) => {
                check_if_due(&application);
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
    });
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

/// The automatic check: if it is on and the last one is a day old.
fn check_if_due(application: &adw::Application) {
    let Some(window) = crate::application::main_window(application) else {
        return;
    };
    let config = window.config_snapshot();
    let now = now();
    if !config.updates.check_automatically || !updates::is_due(config.updates.last_check, now) {
        return;
    }
    // Before the request: one that fails is not repeated before tomorrow.
    if !remember(&window, "updates.last_check", now) {
        return;
    }
    let weak = application.downgrade();
    request(&window, move |result| {
        let Some(window) = weak
            .upgrade()
            .and_then(|application| crate::application::main_window(&application))
        else {
            return;
        };
        match result {
            Ok(Some(release)) => announce(&window, &release),
            Ok(None) => {}
            Err(error) => log_failure(&error),
        }
    });
}

/// Asks GitHub for the releases of the channel in effect.
fn request(window: &LcmdWindow, done: impl FnOnce(Result<Option<Release>, CheckError>) + 'static) {
    let channel = window
        .config_snapshot()
        .updates
        .channel_for(lcmd_core::VERSION);
    fetch(
        updates::request_url(updates::RELEASES_API, channel),
        move |answer| done(updates::outcome(answer, channel, lcmd_core::VERSION)),
    );
}

#[cfg(not(test))]
fn fetch(url: String, done: impl FnOnce(Result<Vec<u8>, CheckError>) + 'static) {
    let request = gio::spawn_blocking(move || {
        lcmd_cloud::releases::get(
            &url,
            concat!("lcmd/", env!("CARGO_PKG_VERSION")),
            updates::system_proxy().as_deref(),
        )
    });
    glib::spawn_future_local(async move {
        if let Ok(answer) = request.await {
            done(answer);
        }
    });
}

#[cfg(test)]
use seam::fetch;

/// Writes what the check remembers into `state.toml`; false without a
/// configuration to keep it in.
fn remember<T: serde::Serialize>(window: &LcmdWindow, key: &str, value: T) -> bool {
    let store = window.config_store();
    let mut store = store.borrow_mut();
    let Some(store) = store.as_mut() else {
        return false;
    };
    if let Err(error) = store.set(key, value).and_then(|()| store.save()) {
        eprintln!("Configuration: {error}");
    }
    true
}

fn log_failure(error: &CheckError) {
    let detail = match error {
        CheckError::Unreachable(detail) => detail.as_str(),
        _ => "",
    };
    lcmd_core::diagnostics::breadcrumb(
        lcmd_core::diagnostics::Kind::Info,
        &format!("update check: {error} {detail}"),
    );
}

/// The quiet notice of the automatic check, once for each version.
fn announce(window: &LcmdWindow, release: &Release) {
    let updates = window.config_snapshot().updates;
    // Turned off while the answer was on its way.
    if !updates.check_automatically || updates.announced == release.version {
        return;
    }
    remember(window, "updates.announced", &release.version);
    let page = release.page();
    window.notify(
        Notice::new(
            // Translators: {version} is a version number such as 1.2.0.
            gettext("lcmd {version} is available").fill(&[("version", &release.version)]),
        )
        .anywhere()
        .timeout(0)
        .yielding()
        .action(gettext("Download…"), move |window| {
            open_page(window, &page);
        }),
    );
}

fn open_page(window: &LcmdWindow, page: &str) {
    crate::window::about::open_address(window, page);
}

/// "Check for updates…": asks now and says what came of it.
pub(crate) fn check_now(window: &LcmdWindow) {
    if ASKING.replace(true) {
        return;
    }
    let progress = adw::Toast::new(&gettext("Checking for updates…"));
    progress.set_timeout(0);
    window.add_toast(progress.clone());
    remember(window, "updates.last_check", now());
    let channel = window
        .config_snapshot()
        .updates
        .channel_for(lcmd_core::VERSION);
    let weak = window.downgrade();
    request(window, move |result| {
        ASKING.set(false);
        progress.dismiss();
        let Some(window) = weak.upgrade() else {
            return;
        };
        if let Ok(Some(release)) = &result {
            // The user knows of it now.
            remember(&window, "updates.announced", &release.version);
        }
        answer_dialog(&result, channel).present(Some(&window));
    });
}

fn answer_dialog(
    result: &Result<Option<Release>, CheckError>,
    channel: UpdateChannel,
) -> QuestionDialog {
    let current = lcmd_core::VERSION;
    let (heading, body, page) = match result {
        Ok(Some(release)) => {
            let body = match &release.date {
                // Translators: {date} is a day such as 2027-01-31, {current}
                // a version number.
                Some(date) => gettext("Released on {date}. You have version {current}.")
                    .fill(&[("date", date), ("current", &current)]),
                // Translators: {current} is a version number.
                None => gettext("You have version {current}.").fill(&[("current", &current)]),
            };
            (
                // Translators: {version} is a version number such as 1.2.0.
                gettext("lcmd {version} is available").fill(&[("version", &release.version)]),
                body,
                Some(release.page()),
            )
        }
        Ok(None) => (
            // Translators: {version} is a version number such as 1.2.0.
            gettext("lcmd {version} is the newest version").fill(&[("version", &current)]),
            if channel == UpdateChannel::Preview {
                gettext("Update channel: Preview (beta)")
            } else {
                gettext("Update channel: Stable")
            },
            None,
        ),
        Err(error) => {
            log_failure(error);
            (
                gettext("Could not check for updates"),
                error.to_string(),
                None,
            )
        }
    };
    let dialog = QuestionDialog::new(Some(&heading), Some(&body));
    dialog.set_widget_name(DIALOG_NAME);
    dialog.add_response("close", &gettext("Close"));
    dialog.set_close_response("close");
    if let Some(page) = page {
        dialog.add_response("open", &gettext("Open download page"));
        dialog.set_response_appearance("open", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("open"));
        let page = Rc::new(page);
        dialog.connect_response(Some("open"), move |dialog, _| {
            if let Some(window) = dialog.root().and_downcast::<LcmdWindow>() {
                open_page(&window, &page);
            }
        });
    } else {
        dialog.set_default_response(Some("close"));
    }
    dialog
}

/// Test only: forget that the timer and a request of an earlier window run.
#[cfg(test)]
pub(crate) fn reset_for_test() {
    SCHEDULED.set(false);
    ASKING.set(false);
}

/// The GUI tests never ask a server: each request waits for the test's answer.
#[cfg(test)]
pub(crate) mod seam {
    use std::cell::RefCell;

    use lcmd_core::updates::CheckError;

    type Done = Box<dyn FnOnce(Result<Vec<u8>, CheckError>)>;

    thread_local! {
        static WAITING: RefCell<Vec<(String, Done)>> = const { RefCell::new(Vec::new()) };
        static ASKED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn fetch(url: String, done: impl FnOnce(Result<Vec<u8>, CheckError>) + 'static) {
        ASKED.with_borrow_mut(|asked| asked.push(url.clone()));
        WAITING.with_borrow_mut(|waiting| waiting.push((url, Box::new(done))));
    }

    /// The addresses asked for since the last call.
    pub(crate) fn asked() -> Vec<String> {
        ASKED.take()
    }

    /// Answers every request that waits.
    pub(crate) fn answer(answer: &Result<Vec<u8>, CheckError>) {
        for (_, done) in WAITING.take() {
            done(answer.clone());
        }
    }
}
