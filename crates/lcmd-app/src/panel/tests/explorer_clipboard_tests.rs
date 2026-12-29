//! GUI tests of copy, cut and paste with Windows Explorer's clipboard formats,
//! against the real clipboard: what Explorer reads is read back, and what it
//! writes is written here. Ignored: each must run in its own process on an
//! interactive desktop.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use clipboard_win::{Clipboard, raw};
use gtk::prelude::*;
use lcmd_core::location::ArchivePath;
use lcmd_core::windows_clipboard::{drop_effect, encode_drop_files, is_move, parse_drop_files};
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};
use libadwaita::prelude::AdwDialogExt;

use crate::panel::interactions::Interactions;
use crate::window::{LcmdWindow, WindowOptions};

const CF_HDROP: u32 = 15;
const NAME: &str = "Zoë Müller 😀.txt";

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    left: PathBuf,
    right: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    /// `left` holds [`NAME`] and `test.zip`, `right` is empty.
    fn new(id: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (left, right) = (root.join("left"), root.join("right"));
        for folder in [&left, &right, &root.join("config")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(left.join(NAME), "local").unwrap();
        crate::tests::test_input::write_zip(&left.join("test.zip"), &[("guide.txt", "guide")]);
        empty_clipboard();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            root,
            left,
            right,
            _app: app,
        };
        harness.listed(Side::Left, NAME);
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
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; toasts {:?}",
                self.toasts()
            );
            Self::pump(Duration::from_millis(10));
        }
    }

    fn idle(&self) {
        Self::pump(Duration::from_millis(300));
        self.wait("jobs done", &|| self.window.operations().test_jobs_idle());
        Self::pump(Duration::from_millis(300));
    }

    fn listed(&self, side: Side, name: &str) {
        self.wait(name, &|| {
            self.window.panel_fs_info(side).is_some()
                && self
                    .window
                    .panel(side)
                    .entries()
                    .iter()
                    .any(|entry| entry.name == name)
        });
    }

    /// Puts the cursor on `name` of the panel of `side`.
    fn cursor(&self, side: Side, name: &str) {
        self.listed(side, name);
        self.window.dispatch(Msg::SwitchActiveTo(side));
        let entry = self
            .window
            .panel(side)
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.location.clone())
            .unwrap();
        self.window.panel(side).select_location(&entry);
        self.window.panel(side).focus_list();
        Self::pump(Duration::from_millis(200));
    }

    fn activate(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
        Self::pump(Duration::from_millis(300));
    }

    fn paste_in(&self, side: Side) {
        self.window.dispatch(Msg::SwitchActiveTo(side));
        Self::pump(Duration::from_millis(200));
        self.activate("clipboard-paste");
    }

    fn toasts(&self) -> Vec<String> {
        fn collect(widget: &gtk::Widget, inside: bool, found: &mut Vec<String>) {
            let inside = inside || widget.css_name() == "toast";
            if inside && let Some(label) = widget.downcast_ref::<gtk::Label>() {
                found.push(label.text().to_string());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                collect(&current, inside, found);
                child = current.next_sibling();
            }
        }
        let mut found = Vec::new();
        collect(self.window.upcast_ref(), false, &mut found);
        found
    }

    fn answer(&self, response: &str) {
        self.wait("question", &|| {
            self.window.operations().test_question().is_some()
        });
        let question = self.window.operations().test_question().unwrap();
        question.emit_by_name::<()>("response", &[&response]);
        question.close();
        self.idle();
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        empty_clipboard();
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn open_clipboard() -> Clipboard {
    Clipboard::new_attempts(1000).expect("clipboard")
}

fn empty_clipboard() {
    let _clipboard = open_clipboard();
    raw::empty().unwrap();
}

fn effect_format() -> u32 {
    raw::register_format("Preferred DropEffect").unwrap().get()
}

/// What Explorer does for Ctrl+C or Ctrl+X on `paths`.
fn explorer_takes(paths: &[PathBuf], cut: bool) {
    let paths: Vec<Vec<u16>> = paths
        .iter()
        .map(|path| path.as_os_str().encode_wide().collect())
        .collect();
    {
        let _clipboard = open_clipboard();
        raw::empty().unwrap();
        raw::set_without_clear(CF_HDROP, &encode_drop_files(&paths)).unwrap();
        raw::set_without_clear(effect_format(), &drop_effect(cut)).unwrap();
    }
    // GDK notices the other program.
    Harness::pump(Duration::from_millis(500));
}

/// What Explorer would paste: the files and whether they are moved.
fn explorer_sees() -> Option<(Vec<PathBuf>, bool)> {
    let _clipboard = open_clipboard();
    if !raw::is_format_avail(CF_HDROP) {
        return None;
    }
    let (mut list, mut effect) = (Vec::new(), Vec::new());
    raw::get_vec(CF_HDROP, &mut list).unwrap();
    raw::get_vec(effect_format(), &mut effect).unwrap();
    let paths = parse_drop_files(&list)
        .unwrap()
        .iter()
        .map(|path| PathBuf::from(OsString::from_wide(path)))
        .collect();
    Some((paths, is_move(&effect)))
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| format!("{error}"))
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn explorer_reads_what_lcmd_copies_and_cuts() {
    let h = Harness::new("winclipout");
    let source = h.left.join(NAME);
    h.cursor(Side::Left, NAME);
    h.activate("clipboard-copy");
    assert_eq!(explorer_sees(), Some((vec![source.clone()], false)));
    h.activate("clipboard-cut");
    assert_eq!(explorer_sees(), Some((vec![source.clone()], true)));

    // Text leaves no older file list behind.
    h.activate("copy-names");
    h.wait("no files after names", &|| explorer_sees().is_none());

    // Neither do files only lcmd can take, and they are what Paste takes.
    h.activate("clipboard-copy");
    assert!(explorer_sees().is_some());
    Interactions::test_set_internal_clipboard(
        vec![Location::Archive {
            container: Box::new(Location::local(h.left.join("test.zip"))),
            inner: ArchivePath("guide.txt".into()),
        }],
        false,
    );
    h.wait("no files after an archive member", &|| {
        explorer_sees().is_none()
    });
    h.paste_in(Side::Right);
    h.wait("member pasted", &|| h.right.join("guide.txt").exists());
    h.idle();
    assert!(!h.right.join(NAME).exists());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn lcmd_pastes_its_own_copy_and_cut() {
    let h = Harness::new("winclipown");
    h.cursor(Side::Left, NAME);
    h.activate("clipboard-copy");
    h.paste_in(Side::Right);
    h.wait("copied", &|| h.right.join(NAME).exists());
    h.idle();
    assert!(explorer_sees().is_some(), "a copy stays on the clipboard");

    std::fs::remove_file(h.right.join(NAME)).unwrap();
    h.cursor(Side::Left, NAME);
    h.activate("clipboard-cut");
    h.paste_in(Side::Right);
    h.wait("moved", &|| {
        h.right.join(NAME).exists() && !h.left.join(NAME).exists()
    });
    h.idle();
    h.wait("clipboard emptied", &|| explorer_sees().is_none());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn files_from_explorer_are_copied_or_moved() {
    let h = Harness::new("winclipin");
    let outside = h.root.join("from explorer");
    std::fs::create_dir_all(outside.join("folder")).unwrap();
    std::fs::write(outside.join("folder").join("inner.txt"), "inner").unwrap();
    std::fs::write(outside.join(NAME), "theirs").unwrap();
    let sources = [outside.join("folder"), outside.join(NAME)];

    // Newer than files lcmd copied itself, of either kind.
    h.cursor(Side::Left, NAME);
    h.activate("clipboard-copy");
    explorer_takes(&sources, false);
    assert!(Interactions::test_clipboard_pastable());
    h.paste_in(Side::Right);
    h.wait("copied", &|| h.right.join(NAME).exists());
    h.idle();
    assert_eq!(read(&h.right.join(NAME)), "theirs");
    assert_eq!(read(&h.right.join("folder").join("inner.txt")), "inner");
    assert!(sources.iter().all(|path| path.exists()));

    std::fs::remove_file(h.right.join(NAME)).unwrap();
    std::fs::remove_dir_all(h.right.join("folder")).unwrap();
    Interactions::test_set_internal_clipboard(vec![Location::local(h.left.join(NAME))], false);
    Harness::pump(Duration::from_millis(300));
    explorer_takes(&sources, true);
    h.paste_in(Side::Right);
    h.wait("moved", &|| {
        h.right.join(NAME).exists() && sources.iter().all(|path| !path.exists())
    });
    h.idle();
    assert_eq!(read(&h.right.join(NAME)), "theirs");
    h.wait("clipboard emptied", &|| explorer_sees().is_none());
    assert!(!Interactions::test_clipboard_pastable());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_cut_empties_only_the_clipboard_it_was_read_from() {
    let h = Harness::new("winclipkeep");
    let outside = h.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join(NAME), "theirs").unwrap();
    std::fs::write(outside.join("later.txt"), "later").unwrap();
    std::fs::write(h.right.join(NAME), "older").unwrap();
    h.listed(Side::Right, NAME);

    // Skipped: nothing moved, the cut stays.
    explorer_takes(&[outside.join(NAME)], true);
    h.paste_in(Side::Right);
    h.answer("skip");
    assert_eq!(explorer_sees(), Some((vec![outside.join(NAME)], true)));

    // Something else was copied while the job asked: it stays.
    h.paste_in(Side::Right);
    h.wait("question", &|| {
        h.window.operations().test_question().is_some()
    });
    explorer_takes(&[outside.join("later.txt")], false);
    h.answer("overwrite");
    assert_eq!(read(&h.right.join(NAME)), "theirs");
    assert_eq!(
        explorer_sees(),
        Some((vec![outside.join("later.txt")], false))
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_list_with_a_path_lcmd_does_not_accept_pastes_nothing() {
    let h = Harness::new("winclipbad");
    let outside = h.root.join("good.txt");
    std::fs::write(&outside, "good").unwrap();
    explorer_takes(&[outside, PathBuf::from(r"\\.\C:\Windows")], true);
    h.paste_in(Side::Right);
    h.wait("refusal", &|| {
        h.toasts()
            .iter()
            .any(|toast| toast.starts_with("Nothing was pasted"))
    });
    h.idle();
    assert!(!h.right.join("good.txt").exists());
    assert!(explorer_sees_something());
}

fn explorer_sees_something() -> bool {
    let _clipboard = open_clipboard();
    raw::is_format_avail(CF_HDROP)
}
