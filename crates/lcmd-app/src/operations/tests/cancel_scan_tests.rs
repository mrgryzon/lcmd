//! GUI test of cancelling a permanent delete of a big folder at once: the user
//! clicks Cancel in the progress window while the job still checks and walks the
//! folder, and the job ends without waiting for the walk. Ignored: each test must
//! run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use lcmd_core::{AppState, Location, Msg, Side};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

const FOLDERS: usize = 100;
const FILES_PER_FOLDER: usize = 500;

fn pump(seconds: u64, done: &dyn Fn() -> bool) -> bool {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while !done() && Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    done()
}

fn count_files(root: &std::path::Path) -> usize {
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| {
            let path = entry.path();
            if path.is_dir() { count_files(&path) } else { 1 }
        })
        .sum()
}

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
}

impl Harness {
    fn new(id: &str) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let application = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        application.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir_all(&right).unwrap();
        for folder in 0..FOLDERS {
            let dir = left
                .join("big")
                .join(format!("d{}", folder % 10))
                .join(format!("e{folder}"));
            std::fs::create_dir_all(&dir).unwrap();
            for file in 0..FILES_PER_FOLDER {
                std::fs::write(dir.join(format!("f{file}")), b"x").unwrap();
            }
        }
        let store = lcmd_core::ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &application,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 700);
        window.present();
        let harness = Self { window, root };
        assert!(pump(PATIENCE_SECS, &|| harness.listed()));
        harness
    }

    fn listed(&self) -> bool {
        let state = self.window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        matches!(tab.load, lcmd_core::LoadState::Loaded { .. }) && tab.listing.entries.len() == 1
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn cancel_in_the_progress_window_stops_a_big_delete_at_once() {
    let h = Harness::new("cancelscan");
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    gio::prelude::ActionGroupExt::activate_action(&h.window, "mark-all", None);
    gio::prelude::ActionGroupExt::activate_action(&h.window, "delete-permanent", None);
    let ops = h.window.operations().clone();
    assert!(pump(PATIENCE_SECS, &|| ops.test_has_alert()));
    ops.test_confirm_delete();
    // The progress window opens with the job, which is still looking at the folder.
    assert!(pump(PATIENCE_SECS, &|| ops
        .test_progress_window()
        .is_some()));
    let asked = Instant::now();
    ops.test_click_progress_cancel();
    assert!(pump(PATIENCE_SECS, &|| ops.test_jobs_idle()));
    let took = asked.elapsed();
    assert!(
        took < Duration::from_millis(900),
        "the cancel took {took:?}"
    );
    let left = count_files(&h.root.join("left/big"));
    assert!(
        left > 0,
        "the delete finished before it could be cancelled ({took:?})"
    );
}
