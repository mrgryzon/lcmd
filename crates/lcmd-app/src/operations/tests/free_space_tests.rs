//! GUI test of the free-space check: a copy that needs more room than the
//! destination has asks "Not enough free space on …" (Cancel copies nothing,
//! Copy anyway copies), and a file a FAT destination cannot store is reported
//! before the copy starts (Skip those files, Cancel). The free space is set
//! through a test hook; the FAT destination is a backend that reports FAT's
//! limits.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{
    AppState, CancelToken, Entry, FsInfo, LocalVfs, Location, Msg, ReadSeek, Side, Vfs, VfsCaps,
    VfsError, WriteOpts,
};
use libadwaita as adw;

use crate::operations::QuestionDialog;
use crate::window::{LcmdWindow, WindowOptions};

fn pump(seconds: u64, done: &dyn Fn() -> bool) -> bool {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(seconds);
    while !done() && std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    done()
}

/// The real file system with the limits of FAT (files below 4 GiB).
struct Fat(LocalVfs);

impl Vfs for Fat {
    fn capabilities(&self) -> VfsCaps {
        self.0.capabilities()
    }
    fn info(&self, location: &Location) -> FsInfo {
        let mut info = self.0.info(location);
        info.label = std::borrow::Cow::Borrowed("Local file system (vfat)");
        info.traits.max_file_size = Some(u64::from(u32::MAX));
        info
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        self.0.read_dir(location, cancel, sink)
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.0.stat(location)
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.0.open_read(location)
    }
    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, VfsError> {
        self.0.open_write(location, opts)
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        self.0.create_dir(location)
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        self.0.remove(location, recursive)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        self.0.rename(from, to)
    }
}

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    left: PathBuf,
    right: PathBuf,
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
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("big.bin"), vec![7u8; 100 * 1024]).unwrap();
        std::fs::write(left.join("small.txt"), b"small").unwrap();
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
        Self {
            window,
            root,
            left,
            right,
        }
    }

    #[allow(clippy::unused_self)]
    fn wait(&self, done: &dyn Fn() -> bool) -> bool {
        pump(PATIENCE_SECS, done)
    }

    fn listed(&self, names: &[&str]) -> bool {
        let state = self.window.state_snapshot();
        let tab = state.panel(Side::Left).active_tab();
        if !matches!(tab.load, lcmd_core::LoadState::Loaded { .. }) {
            return false;
        }
        let mut found: Vec<_> = tab
            .listing
            .entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        found.sort();
        found == names
    }

    fn activate(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
    }

    fn idle(&self) -> bool {
        self.window.operations().test_jobs_idle()
    }

    /// Copies everything in the left folder (F5, then the dialog's Copy) and
    /// waits for the question.
    fn copy_all_and_wait_for_question(&self) -> QuestionDialog {
        self.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        assert!(self.wait(&|| self.listed(&["big.bin", "small.txt"])));
        self.activate("mark-all");
        self.activate("copy");
        assert!(self.wait(&|| self.window.operations().test_has_form()));
        self.window.operations().test_submit_form("Copy");
        assert!(self.wait(&|| self.window.operations().test_question().is_some()));
        self.window.operations().test_question().unwrap()
    }

    fn answer(&self, question: &QuestionDialog, response: &str) {
        assert!(question.has_response(response), "{response} is offered");
        question.emit_by_name::<()>("response", &[&response]);
        question.close();
        assert!(self.wait(&|| self.idle() && self.window.operations().test_question().is_none()));
    }

    #[allow(clippy::unused_self)]
    fn names_in(&self, folder: &std::path::Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Light and dark screenshots of the open question, when `LCMD_SHOT_DIR` is set.
    fn shoot(&self, name: &str) {
        let Some(dir) = std::env::var_os("LCMD_SHOT_DIR").map(PathBuf::from) else {
            return;
        };
        for (scheme_name, scheme) in [
            ("light", adw::ColorScheme::ForceLight),
            ("dark", adw::ColorScheme::ForceDark),
        ] {
            adw::StyleManager::default().set_color_scheme(scheme);
            pump(1, &|| false);
            crate::devtools::window_texture(&self.window)
                .expect("window texture")
                .save_to_png(dir.join(format!("{name}-{scheme_name}.png")))
                .expect("save");
        }
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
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
fn a_copy_that_does_not_fit_asks_and_cancel_or_copy_anyway_decide() {
    let h = Harness::new("freespace");
    h.window.operations().test_set_free_space(Some(1000));

    // Cancel: the question names the destination and the sizes; nothing is
    // copied.
    let question = h.copy_all_and_wait_for_question();
    assert_eq!(question.heading().as_deref(), Some("Not enough free space"));
    let body = question.body();
    assert!(
        body.starts_with(&format!("Not enough free space on {}: ", h.right.display()))
            && body.contains("needed")
            && body.ends_with("1000 B free"),
        "{body}"
    );
    for response in ["abort", "anyway"] {
        assert!(question.has_response(response), "{response}");
    }
    assert_eq!(question.default_response().as_deref(), Some("abort"));
    h.shoot("free-space");
    h.answer(&question, "abort");
    assert_eq!(h.names_in(&h.right), Vec::<String>::new(), "nothing copied");

    // Copy anyway.
    let question = h.copy_all_and_wait_for_question();
    h.answer(&question, "anyway");
    assert!(h.wait(&|| h.names_in(&h.right) == ["big.bin", "small.txt"]));

    // Enough room: no question.
    for name in ["big.bin", "small.txt"] {
        std::fs::remove_file(h.right.join(name)).unwrap();
    }
    h.window.operations().test_set_free_space(Some(1 << 30));
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.activate("mark-all");
    h.activate("copy");
    assert!(h.wait(&|| h.window.operations().test_has_form()));
    h.window.operations().test_submit_form("Copy");
    assert!(h.wait(&|| h.names_in(&h.right) == ["big.bin", "small.txt"]));
    assert!(h.window.operations().test_question().is_none());
    assert!(h.wait(&|| h.idle()));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_file_too_large_for_fat_is_reported_before_the_copy_starts() {
    let h = Harness::new("fatlimit");
    // A sparse file one byte beyond what FAT stores.
    std::fs::File::create(h.left.join("big.iso"))
        .unwrap()
        .set_len(1 << 32)
        .unwrap();
    h.window.registry().register(
        Location::local(&h.right),
        std::sync::Arc::new(Fat(LocalVfs)),
    );
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.activate("refresh");
    assert!(h.wait(&|| h.listed(&["big.bin", "big.iso", "small.txt"])));
    h.activate("mark-all");
    h.activate("copy");
    assert!(h.wait(&|| h.window.operations().test_has_form()));
    h.window.operations().test_submit_form("Copy");
    assert!(h.wait(&|| h.window.operations().test_question().is_some()));
    let question = h.window.operations().test_question().unwrap();
    assert_eq!(
        question.heading().as_deref(),
        Some("Files too large for the destination")
    );
    let body = question.body();
    assert!(
        body.contains("1 file cannot be stored on")
            && body.contains("cannot store files larger than 4 GiB")
            && body.ends_with("big.iso"),
        "{body}"
    );
    for response in ["abort", "skip"] {
        assert!(question.has_response(response), "{response}");
    }
    assert_eq!(question.default_response().as_deref(), Some("abort"));
    h.shoot("files-too-large");

    // Cancel: nothing is copied, not even the files that fit.
    h.answer(&question, "abort");
    assert_eq!(h.names_in(&h.right), Vec::<String>::new());

    // Skip those files: the others are copied.
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.activate("mark-all");
    h.activate("copy");
    assert!(h.wait(&|| h.window.operations().test_has_form()));
    h.window.operations().test_submit_form("Copy");
    assert!(h.wait(&|| h.window.operations().test_question().is_some()));
    let question = h.window.operations().test_question().unwrap();
    h.answer(&question, "skip");
    assert!(h.wait(&|| h.names_in(&h.right) == ["big.bin", "small.txt"]));
}
