//! GUI tests: what a screen reader is told while a job runs (live progress
//! announcements of the progress window). Ignored: each test must run in its
//! own process on an isolated X11 display (see `places_tests`).
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, JobPhase, JobProgress, Location, Outcome, Side};

use crate::{
    a11y::take_announcements,
    window::{LcmdWindow, WindowOptions},
};

const FAKE: u64 = 9_100_000;

struct Harness {
    window: LcmdWindow,
    _app: libadwaita::Application,
    directory: std::path::PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let work = directory.join("work");
        std::fs::create_dir_all(work.join("src")).unwrap();
        std::fs::create_dir_all(work.join("dst")).unwrap();
        for index in 0..8 {
            std::fs::write(
                work.join("src").join(format!("f{index}.bin")),
                vec![7u8; 400_000],
            )
            .unwrap();
        }
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(
                Location::local(work.join("src")),
                Location::local(work.join("dst")),
            ),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            _app: app,
            directory,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        // A panel that is slow to read its folder says so ("Reading… src"):
        // that must be over before a test listens for what a job says.
        harness.wait("both folders read", &|| {
            let state = harness.window.state_snapshot();
            [Side::Left, Side::Right].into_iter().all(|side| {
                matches!(
                    state.panel(side).active_tab().load,
                    lcmd_core::LoadState::Loaded { .. }
                )
            })
        });
        harness
    }

    fn pump(duration: Duration) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn transferring(done: u64, total: u64) -> JobProgress {
    JobProgress {
        bytes_done: done,
        bytes_total: total,
        files_done: done / 10,
        files_total: total / 10,
        ..JobProgress::default()
    }
}

/// A made-up job with the progress window open: it says that it started,
/// then a percentage at steps, a pause, and the end, and stays within a bound.
#[test]
#[ignore = "GUI test: needs its own process and an X11 display"]
fn progress_announce_started_percentages_pause_and_end() {
    let h = Harness::new("progress-announce-fake");
    let ops = h.window.operations().clone();
    ops.test_set_announce_interval(Duration::ZERO);
    ops.test_insert_job(FAKE, "Copied items", Side::Left);
    take_announcements();
    ops.test_show_progress(FAKE);
    Harness::pump(Duration::from_millis(300));
    for done in (0..=100).step_by(5) {
        ops.test_progress_event(FAKE, transferring(done, 100));
    }
    ops.test_progress_event(FAKE, transferring(100, 100));
    // Pausing.
    let window = ops.test_progress_window().expect("progress window");
    crate::operations::click(&crate::operations::descendants(&window), "Pause").unwrap();
    // A job that stands still claims no speed and no remaining time.
    let details = crate::operations::descendants(&window)
        .into_iter()
        .find(|widget| widget.widget_name() == "job-details")
        .and_then(|widget| widget.downcast::<gtk::Label>().ok())
        .expect("details line");
    let line = details.label();
    assert!(
        line.ends_with("Paused") && !line.contains("ETA"),
        "{line:?}"
    );
    ops.test_finish_job(FAKE, Outcome::Ok);
    Harness::pump(Duration::from_millis(300));
    let said = take_announcements();
    eprintln!("{said:#?}");
    assert!(said[0].starts_with("Started: Copied items"), "{said:?}");
    let percents: Vec<&String> = said.iter().filter(|text| text.contains("% done")).collect();
    assert!(!percents.is_empty(), "no percentage in {said:?}");
    assert!(
        percents.iter().any(|text| text.contains("50% done")),
        "{said:?}"
    );
    assert!(
        said.iter().any(|text| text == "Copied items paused"),
        "{said:?}"
    );
    let end = said.last().expect("an end message");
    assert!(end.starts_with("Copied items"), "{said:?}");
    assert!(end.contains("items"), "{said:?}");
    // 100 progress events, but one start, at most nine steps, a pause and the end.
    assert!(said.len() <= 13, "too many messages: {said:?}");
}

/// Without a progress window or job list open nothing is said.
#[test]
#[ignore = "GUI test: needs its own process and an X11 display"]
fn progress_announce_silent_when_nothing_is_open() {
    let h = Harness::new("progress-announce-silent");
    let ops = h.window.operations().clone();
    ops.test_set_announce_interval(Duration::ZERO);
    ops.test_insert_job(FAKE, "Copied items", Side::Left);
    take_announcements();
    for done in (0..=100).step_by(10) {
        ops.test_progress_event(FAKE, transferring(done, 100));
    }
    ops.test_finish_job(FAKE, Outcome::Ok);
    Harness::pump(Duration::from_millis(300));
    let said = take_announcements();
    assert!(said.is_empty(), "{said:?}");
}

/// A real copy, run in the background, whose progress window is opened
/// afterwards (as the Background jobs command does).
#[test]
#[ignore = "GUI test: needs its own process and an X11 display"]
fn progress_announce_real_copy() {
    let h = Harness::new("progress-announce-copy");
    let ops = h.window.operations().clone();
    ops.test_set_announce_interval(Duration::ZERO);
    ops.test_hold_jobs();
    Harness::pump(Duration::from_millis(600));
    gio::prelude::ActionGroupExt::activate_action(&h.window, "mark-all", None);
    Harness::pump(Duration::from_millis(200));
    gio::prelude::ActionGroupExt::activate_action(&h.window, "copy", None);
    h.wait("copy form", &|| ops.test_has_form());
    Harness::pump(Duration::from_millis(400));
    take_announcements();
    ops.test_submit_copy();
    h.wait("the job", &|| !ops.test_job_ids().is_empty());
    ops.show_background_jobs();
    h.wait("progress window", &|| ops.test_progress_window().is_some());
    ops.test_release_jobs();
    h.wait("the end of the job", &|| ops.test_jobs_idle());
    Harness::pump(Duration::from_millis(300));
    // The panels' own status messages are not the job's.
    let said: Vec<String> = take_announcements()
        .into_iter()
        .filter(|text| text.starts_with("Cop") || text.starts_with("Started:"))
        .collect();
    eprintln!("{said:#?}");
    assert!(
        said.first().is_some_and(|text| text.contains("Copy")),
        "{said:?}"
    );
    assert!(
        said.last()
            .is_some_and(|text| text.starts_with("Copied items ·")),
        "{said:?}"
    );
    assert!(said.len() <= 14, "too many messages: {said:?}");
}

/// Pauses and resumes a held job twice: the first press may be the first thing
/// the announcer hears of the job, which it says as its start.
fn pause_and_resume(window: &gtk::Window) {
    for label in ["Pause", "Resume", "Pause", "Resume"] {
        crate::operations::click(&crate::operations::descendants(window), label).unwrap();
        Harness::pump(Duration::from_millis(200));
    }
}

/// A copy whose files are verified is called "Copy" while it runs and while it
/// is paused; only its result says that the files were verified.
#[test]
#[ignore = "GUI test: needs its own process and an X11 display"]
fn progress_announce_verified_copy_is_named_like_a_copy_while_it_runs() {
    let h = Harness::new("progress-announce-verified");
    h.window
        .save_config_setting("file_ops.verify_after_copy", &true)
        .unwrap();
    let ops = h.window.operations().clone();
    ops.test_set_announce_interval(Duration::ZERO);
    ops.test_hold_jobs();
    Harness::pump(Duration::from_millis(600));
    gio::prelude::ActionGroupExt::activate_action(&h.window, "mark-all", None);
    Harness::pump(Duration::from_millis(200));
    gio::prelude::ActionGroupExt::activate_action(&h.window, "copy", None);
    h.wait("copy form", &|| ops.test_has_form());
    Harness::pump(Duration::from_millis(400));
    take_announcements();
    ops.test_submit_copy();
    h.wait("the job", &|| !ops.test_job_ids().is_empty());
    ops.show_background_jobs();
    h.wait("progress window", &|| ops.test_progress_window().is_some());
    let window = ops.test_progress_window().expect("progress window");
    assert_eq!(window.title().as_deref(), Some("Copy"));
    pause_and_resume(&window);
    ops.test_release_jobs();
    h.wait("the end of the job", &|| ops.test_jobs_idle());
    Harness::pump(Duration::from_millis(300));
    let said = take_announcements();
    eprintln!("{said:#?}");
    assert!(said.iter().any(|text| text == "Copy paused"), "{said:?}");
    let end = "Copied and verified items · 8 items";
    assert!(said.iter().any(|text| text == end), "{said:?}");
    assert!(
        said.iter()
            .all(|text| text == end || !text.contains("verified items")),
        "{said:?}"
    );
}

/// A permanent delete is called "Delete" while it runs, is paused and when it
/// is cancelled, not "Deleted".
#[test]
#[ignore = "GUI test: needs its own process and an X11 display"]
fn progress_announce_delete_is_named_by_its_action() {
    let h = Harness::new("progress-announce-delete");
    let ops = h.window.operations().clone();
    ops.test_set_announce_interval(Duration::ZERO);
    ops.test_hold_jobs();
    Harness::pump(Duration::from_millis(600));
    gio::prelude::ActionGroupExt::activate_action(&h.window, "mark-all", None);
    Harness::pump(Duration::from_millis(200));
    gio::prelude::ActionGroupExt::activate_action(&h.window, "delete-permanent", None);
    Harness::pump(Duration::from_millis(400));
    take_announcements();
    ops.test_confirm_delete();
    h.wait("the job", &|| !ops.test_job_ids().is_empty());
    ops.show_background_jobs();
    h.wait("progress window", &|| ops.test_progress_window().is_some());
    let window = ops.test_progress_window().expect("progress window");
    assert_eq!(window.title().as_deref(), Some("Delete"));
    pause_and_resume(&window);
    crate::operations::click(&crate::operations::descendants(&window), "Cancel").unwrap();
    ops.test_release_jobs();
    h.wait("the end of the job", &|| ops.test_jobs_idle());
    Harness::pump(Duration::from_millis(300));
    let said = take_announcements();
    eprintln!("{said:#?}");
    assert!(said.iter().any(|text| text == "Delete paused"), "{said:?}");
    assert!(
        said.iter().any(|text| text == "Delete cancelled"),
        "{said:?}"
    );
    assert!(
        said.iter().all(|text| !text.contains("Deleted")),
        "{said:?}"
    );
}

/// A job behind another says so in its progress window and in the job list; one
/// whose turn has come prepares.
#[test]
#[ignore = "GUI test: needs its own process and an X11 display"]
fn progress_announce_queued_job_window_says_it_waits() {
    let h = Harness::new("progress-queued");
    let ops = h.window.operations().clone();
    ops.test_insert_job(FAKE, "Copied items", Side::Left);
    let shown = |state| {
        ops.event(lcmd_core::JobEvent::State { id: FAKE, state });
        if ops.test_progress_window().is_none() {
            ops.test_show_progress(FAKE);
        }
        Harness::pump(Duration::from_millis(600));
        let window = ops.test_progress_window().expect("progress window");
        let status = crate::operations::descendants(&window)
            .into_iter()
            .find(|widget| widget.widget_name() == "job-current")
            .and_downcast::<gtk::Label>()
            .expect("status line")
            .label();
        let (_, _, _, list) = h.window.operation_widgets();
        let listed = crate::operations::descendants(&list)
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
            .any(|label| label.label() == status);
        assert!(listed, "the job list does not say {status:?}");
        status
    };
    assert_eq!(shown(lcmd_core::JobState::Queued), "Waiting in the queue");
    assert_eq!(shown(lcmd_core::JobState::Preparing), "Preparing…");
    assert_eq!(shown(lcmd_core::JobState::Queued), "Waiting in the queue");
    ops.test_finish_job(FAKE, Outcome::Ok);
}

/// With `LCMD_SHOT_DIR` set, saves the screen in both colour schemes.
fn screenshots(name: &str) {
    let (Some(dir), Some(display)) = (
        std::env::var_os("LCMD_SHOT_DIR"),
        std::env::var_os("DISPLAY"),
    ) else {
        return;
    };
    for (scheme, shade) in [
        (libadwaita::ColorScheme::ForceLight, "light"),
        (libadwaita::ColorScheme::ForceDark, "dark"),
    ] {
        libadwaita::StyleManager::default().set_color_scheme(scheme);
        Harness::pump(Duration::from_millis(500));
        let status = std::process::Command::new("import")
            .arg("-display")
            .arg(&display)
            .args(["-window", "root"])
            .arg(std::path::Path::new(&dir).join(format!("{name}-{shade}.png")))
            .status()
            .expect("import");
        assert!(status.success(), "screenshot failed");
    }
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
}

/// A transfer that stops getting anywhere says after a while that it waits for
/// the server, and shows its rate again once data arrives.
#[test]
#[ignore = "GUI test: needs its own process and an X11 display"]
fn progress_of_a_stalled_transfer_says_that_it_waits() {
    let h = Harness::new("progress-stalled");
    let ops = h.window.operations().clone();
    ops.test_insert_job(FAKE, "Copied items", Side::Left);
    ops.test_show_progress(FAKE);
    let at = |done| JobProgress {
        current: Some(Location::Remote {
            uri: "sftp://user@nas.example/films/film.mkv".to_owned(),
        }),
        current_bytes_done: done,
        current_bytes_total: 1000,
        speed_bps: 400,
        eta: Some(Duration::from_secs(3)),
        ..transferring(done, 1000)
    };
    let line = || {
        let window = ops.test_progress_window().expect("progress window");
        crate::operations::descendants(&window)
            .into_iter()
            .find(|widget| widget.widget_name() == "job-details")
            .and_then(|widget| widget.downcast::<gtk::Label>().ok())
            .expect("details line")
            .label()
    };
    let start = Instant::now();
    ops.test_progress_event(FAKE, at(100));
    h.wait("a rate", &|| line().contains("ETA 0:03"));
    h.wait("the waiting line", &|| {
        // The same numbers again are no progress.
        ops.test_progress_event(FAKE, at(100));
        line().contains("Still waiting for nas.example…")
    });
    assert!(start.elapsed() >= Duration::from_secs(5));
    assert!(!line().contains("ETA"), "{}", line());
    screenshots("progress-waiting");
    ops.test_progress_event(FAKE, at(200));
    assert!(line().contains("ETA 0:03"), "{}", line());
    ops.test_remove_job(FAKE);
}

/// A removal on a server that stops answering says that it waits, too; a long
/// step on a disk of this computer is work.
#[test]
#[ignore = "GUI test: needs its own process and an X11 display"]
fn progress_of_a_stalled_removal_on_a_server_says_that_it_waits() {
    let h = Harness::new("progress-stalled-removal");
    let ops = h.window.operations().clone();
    ops.test_insert_job(FAKE, "Deleted items", Side::Left);
    ops.test_show_progress(FAKE);
    let removing = |location| JobProgress {
        phase: JobPhase::Removing,
        phase_target: Some(location),
        files_done: 3,
        files_total: 1,
        ..JobProgress::default()
    };
    let line = || {
        let window = ops.test_progress_window().expect("progress window");
        crate::operations::descendants(&window)
            .into_iter()
            .find(|widget| widget.widget_name() == "job-details")
            .and_then(|widget| widget.downcast::<gtk::Label>().ok())
            .expect("details line")
            .label()
    };
    ops.test_progress_event(FAKE, removing(Location::local("/tmp/folder")));
    Harness::pump(Duration::from_secs(6));
    assert!(!line().contains("Still waiting"), "{}", line());
    ops.test_progress_event(
        FAKE,
        removing(Location::Remote {
            uri: "sftp://user@nas.example/films".to_owned(),
        }),
    );
    // The phase and the count are the same: only the folder differs.
    h.wait("the waiting line", &|| {
        line().contains("Still waiting for nas.example…")
    });
    ops.test_remove_job(FAKE);
}
