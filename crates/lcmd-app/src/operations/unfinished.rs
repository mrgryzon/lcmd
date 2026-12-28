//! Tidying up after an lcmd that ended in the middle of its work: what it left
//! is known from its notes ([`lcmd_core::unfinished`]). They are read on a
//! thread of their own at the start, and again when a disk is mounted, as one
//! that was away is waited for. One message says what became of the files;
//! without any there is none.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use lcmd_core::diagnostics::run::RunInfo;
use lcmd_core::jobs::JobError;
use lcmd_core::parent_location;
use lcmd_core::unfinished::{self, Found};
use lcmd_core::{Location, diagnostics::Kind};

use super::failure_details::{Failure, item_name, present, short_name};
use crate::i18n::{Fill as _, gettext, ngettext};
use crate::window::notice::Notice;
use crate::window::{LcmdWindow, session_windows};

/// The longest folder the message quotes, in characters.
const FOLDER_CHARS: usize = 60;

/// Where the notes are, and how what they lead to comes back.
#[derive(Clone)]
struct Sweeper {
    dir: PathBuf,
    own: String,
    sender: async_channel::Sender<Found>,
}

thread_local! {
    static SWEEPER: RefCell<Option<Sweeper>> = const { RefCell::new(None) };
    static FOUND: RefCell<Option<async_channel::Receiver<Found>>> = const { RefCell::new(None) };
}

/// Has this run take notes and looks at those of earlier ones. Once per
/// process, at the start of the application that shows windows.
pub(crate) fn start(config_dir: Option<&Path>) {
    let Ok(state) = lcmd_core::resolve_state_dir(config_dir) else {
        return;
    };
    let dir = state.join(unfinished::DIR_NAME);
    let run = RunInfo::current();
    unfinished::start(dir.clone(), &run);
    let (sender, receiver) = async_channel::unbounded();
    FOUND.set(Some(receiver));
    SWEEPER.set(Some(Sweeper {
        dir,
        own: run.id,
        sender,
    }));
    sweep();
}

fn sweep() {
    let Some(sweeper) = SWEEPER.with_borrow(Clone::clone) else {
        return;
    };
    // Without a thread the notes wait for the next start.
    let _ = std::thread::Builder::new()
        .name("unfinished-check".to_owned())
        .spawn(move || {
            let found = unfinished::sweep(&sweeper.dir, &sweeper.own);
            if !found.is_empty() {
                let _ = sweeper.sender.send_blocking(found);
            }
        });
}

/// Shows what is found in the window in use, once the start has settled, and
/// looks again whenever a disk comes.
pub(crate) fn follow() {
    let Some(found) = FOUND.take() else {
        return;
    };
    glib::spawn_future_local(async move {
        while let Ok(found) = found.recv().await {
            loop {
                if let Some(window) = session_windows::last_active()
                    && crate::window::quick_tour::ready(&window)
                {
                    show(&window, &found);
                    break;
                }
                glib::timeout_future(Duration::from_millis(100)).await;
            }
        }
    });
    #[cfg(not(windows))]
    {
        use gio::prelude::VolumeMonitorExt as _;
        thread_local! {
            // Kept, or its signals end.
            static MONITOR: gio::VolumeMonitor = gio::VolumeMonitor::get();
        }
        MONITOR.with(|monitor| monitor.connect_mount_added(|_, _| sweep()));
    }
}

/// The message in the window.
fn show(window: &LcmdWindow, found: &Found) {
    crate::diagnostics::breadcrumb(
        Kind::Info,
        &format!(
            "unfinished files of an earlier run: {} removed, {} renamed back, {} left",
            found.removed.len(),
            found.restored.len(),
            found.left.len()
        ),
    );
    let text = message(found);
    // Translators: heading of the dialog that lists the unfinished files an earlier run of lcmd left behind.
    let heading = gettext("Unfinished files");
    let report = Rc::new(Failure::listed(heading, text.clone(), items(found)));
    window.notify(Notice::new(text).high().timeout(0).yielding().action(
        gettext("Details"),
        move |window| {
            present(std::slice::from_ref(&report), window);
        },
    ));
}

fn count(items: usize) -> u64 {
    u64::try_from(items).unwrap_or(u64::MAX)
}

fn folder_of(location: &Location) -> Option<String> {
    parent_location(location).map(|folder| short_name(&folder.to_string(), FOLDER_CHARS))
}

/// The one folder all of `paths` are in.
fn common_folder(paths: &[PathBuf]) -> Option<String> {
    let first = paths.first()?.parent()?;
    paths
        .iter()
        .all(|path| path.parent() == Some(first))
        .then(|| short_name(&first.display().to_string(), FOLDER_CHARS))
}

pub(super) fn message(found: &Found) -> String {
    let mut parts = Vec::new();
    if found.interrupted {
        parts.push(gettext("lcmd ended while files were being copied."));
    }
    // First what the user may want to look at: a toast can be cut short.
    if let [left] = found.left.as_slice()
        && let Some(folder) = folder_of(&left.location)
    {
        parts.push(
            // Translators: an unfinished file that could not be removed; {name} is its name, {folder} the path of its folder.
            gettext("“{name}” may still be in {folder}.")
                .fill(&[("name", &item_name(&left.location)), ("folder", &folder)]),
        );
    } else if !found.left.is_empty() {
        let left = count(found.left.len());
        parts.push(
            ngettext(
                "{n} unfinished file may still be there.",
                "{n} unfinished files may still be there.",
                left,
            )
            .fill(&[("n", &left)]),
        );
    }
    if let [path] = found.restored.as_slice() {
        parts.push(
            // Translators: lcmd had renamed the file {name} out of the way for a moment.
            gettext("“{name}” has its name back.")
                .fill(&[("name", &item_name(&Location::local(path)))]),
        );
    } else if !found.restored.is_empty() {
        let restored = count(found.restored.len());
        parts.push(
            // Translators: lcmd had renamed these files out of the way for a moment.
            ngettext(
                "{n} file has its name back.",
                "{n} files have their names back.",
                restored,
            )
            .fill(&[("n", &restored)]),
        );
    }
    let removed = count(found.removed.len());
    if removed > 0 {
        parts.push(if let Some(folder) = common_folder(&found.removed) {
            // Translators: {folder} is the path of a folder.
            ngettext(
                "{n} unfinished file was removed from {folder}.",
                "{n} unfinished files were removed from {folder}.",
                removed,
            )
            .fill(&[("n", &removed), ("folder", &folder)])
        } else {
            ngettext(
                "{n} unfinished file was removed.",
                "{n} unfinished files were removed.",
                removed,
            )
            .fill(&[("n", &removed)])
        });
    }
    parts.join(" ")
}

/// Each item with what became of it, those that need the user first.
fn items(found: &Found) -> Vec<JobError> {
    let all = |paths: &[PathBuf], message: &str| {
        paths
            .iter()
            .map(|path| JobError {
                location: Location::local(path),
                message: message.to_owned().into(),
            })
            .collect::<Vec<_>>()
    };
    let mut items: Vec<JobError> = found
        .left
        .iter()
        .map(|left| JobError {
            location: left.location.clone(),
            message: left.reason.clone().into(),
        })
        .collect();
    items.extend(all(
        &found.restored,
        // Translators: what became of a file that lcmd had renamed out of the way; shown below its path.
        &gettext("It has its name back."),
    ));
    items.extend(all(
        &found.removed,
        // Translators: what became of an unfinished file; shown below its path.
        &gettext("It was removed."),
    ));
    items
}

#[cfg(test)]
pub(super) fn show_for_test(window: &LcmdWindow, found: &Found) {
    show(window, found);
}
