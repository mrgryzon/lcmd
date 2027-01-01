//! GUI tests of reads that take long (the loading page, cancelling, giving up)
//! and of folders that disappear while a panel shows them.
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, LoadState, LocalVfs, Location, Msg, Side};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::tests::slow_vfs::SlowVfs;
use crate::window::slow_loads::QUIET_SPEED;
use crate::window::{LcmdWindow, WindowOptions};

/// A read that never ends.
const STALLED: Duration = Duration::from_secs(3600);

/// The clock of a read whose panel is to be seen waiting: that lasts from ten
/// seconds to a minute, so ten seconds here. A faster clock made it so short
/// that a busy computer went past it between two looks.
const WAITING_SPEED: u32 = 5;

struct Harness {
    window: LcmdWindow,
    left: PathBuf,
    right: PathBuf,
    _app: adw::Application,
}

impl Harness {
    /// Both panels in folders of their own; `left` holds `a`, `b` and `c`.
    fn new(id: &str) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        for name in ["a", "b", "c"] {
            std::fs::create_dir_all(left.join(name)).unwrap();
            std::fs::write(left.join(name).join("inner.txt"), "x").unwrap();
        }
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(right.join("r.txt"), "r").unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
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
        window.set_default_size(1100, 700);
        window.present();
        let harness = Self {
            window,
            left,
            right,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.listed(Side::Left, &harness.left.clone());
        harness.listed(Side::Right, &harness.right.clone());
        harness
    }

    fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: {:?} {:?}",
                self.window.location(Side::Left),
                self.window.panel(Side::Left).test_page(),
            );
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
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

    fn loaded(&self, side: Side) -> bool {
        self.window
            .with_active_tab(side, |tab| matches!(tab.load, LoadState::Loaded { .. }))
    }

    fn listed(&self, side: Side, folder: &Path) {
        self.wait("listing", &|| {
            self.window.location(side) == Location::local(folder) && self.loaded(side)
        });
    }

    fn go(&self, folder: &Path) {
        self.window.dispatch(Msg::Navigate(Location::local(folder)));
        self.listed(Side::Left, folder);
    }

    fn names(&self, side: Side) -> Vec<String> {
        self.window
            .panel(side)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    }

    fn cursor(&self) -> Option<String> {
        self.window.with_active_tab(Side::Left, |tab| {
            tab.cursor
                .as_ref()
                .map(|key| key.name.to_string_lossy().into_owned())
        })
    }

    fn page(&self) -> String {
        self.window.panel(Side::Left).test_page().0
    }

    /// A folder whose read never ends.
    fn stalled(&self, location: &Location) {
        self.window
            .registry()
            .register(location.clone(), Arc::new(SlowVfs(LocalVfs, STALLED)));
    }

    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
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

    fn gone_notice(&self) {
        self.wait("notice", &|| {
            self.toasts()
                .iter()
                .any(|text| text.contains("no longer exists"))
        });
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn escape_cancels_a_stalled_read_and_goes_back() {
    let h = Harness::new("slowescape");
    let slow = h.left.join("b");
    h.stalled(&Location::local(&slow));
    h.wait("cursor", &|| h.names(Side::Left).len() == 3);
    h.window.dispatch(Msg::Navigate(Location::local(&slow)));
    h.wait("loading page", &|| h.page() == "loading");
    let panel = h.window.panel(Side::Left);
    h.wait("focus on Cancel", &|| {
        panel.loading_cancel_button().has_focus()
    });
    h.press(&["Escape"]);
    h.listed(Side::Left, &h.left.clone());
    assert_eq!(h.page(), "list");
    assert_eq!(h.names(Side::Left), ["a", "b", "c"]);
    h.wait("focus in the list", &|| panel.list_has_focus());
    // The watcher is back.
    std::fs::create_dir(h.left.join("d")).unwrap();
    h.wait("watched", &|| h.names(Side::Left).len() == 4);
    // The other panel was not held.
    std::fs::write(h.right.join("s.txt"), "s").unwrap();
    h.wait("right panel", &|| h.names(Side::Right).len() == 2);
}

/// What changes in the folder that stays shown while another one is opened is
/// there after the cancel, with the cursor, the marks and the view as after a
/// cancel without changes.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn changes_during_a_cancelled_opening_are_shown() {
    let h = Harness::new("slowmissed");
    let folder = h.left.join("a");
    for number in 0..200 {
        std::fs::write(folder.join(format!("f{number:03}")), "x").unwrap();
    }
    std::fs::create_dir(folder.join("slow")).unwrap();
    h.go(&folder);
    h.wait("rows", &|| h.names(Side::Left).len() == 202);
    let key = |name: &str| lcmd_core::EntryKey {
        location: Location::local(folder.join(name)),
        name: name.into(),
    };
    h.window.dispatch(Msg::ToggleMarkEntry(key("f090")));
    h.window.dispatch(Msg::SetCursor(Some(key("f100"))));
    let slow = Location::local(folder.join("slow"));
    h.stalled(&slow);
    let scroll = h.window.panel(Side::Left).view().vadjustment().unwrap();
    let cancelled_after = |change: &dyn Fn()| {
        h.window.dispatch(Msg::Navigate(slow.clone()));
        h.wait("loading page", &|| h.page() == "loading");
        change();
        // Longer than a watcher takes to report it.
        Harness::pump(Duration::from_millis(700));
        h.window
            .panel(Side::Left)
            .loading_cancel_button()
            .emit_clicked();
        h.listed(Side::Left, &folder);
    };
    cancelled_after(&|| ());
    h.wait("the cursor row", &|| scroll.value() > 1000.0);
    Harness::pump(Duration::from_millis(500));
    let place = scroll.value();

    cancelled_after(&|| {
        std::fs::write(folder.join("new.txt"), "x").unwrap();
        std::fs::remove_file(folder.join("f199")).unwrap();
        std::fs::write(folder.join("f150"), "longer").unwrap();
    });
    h.wait("the changes", &|| {
        let entries = h.window.panel(Side::Left).entries();
        let size = |name: &str| {
            entries
                .iter()
                .find(|entry| entry.name == name)
                .and_then(|entry| entry.size)
        };
        size("new.txt") == Some(1) && size("f199").is_none() && size("f150") == Some(6)
    });
    Harness::pump(Duration::from_millis(300));
    assert_eq!(h.cursor().as_deref(), Some("f100"));
    h.window.with_active_tab(Side::Left, |tab| {
        assert_eq!(tab.marks.len(), 1);
        assert!(tab.marks.contains(&key("f090")));
    });
    let now = scroll.value();
    assert!((now - place).abs() < 1.0, "{place} -> {now}");
    // And it is watched again.
    std::fs::write(folder.join("later.txt"), "x").unwrap();
    h.wait("watched", &|| {
        h.names(Side::Left).contains(&"later.txt".to_owned())
    });
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_cancel_button_goes_back() {
    let h = Harness::new("slowbutton");
    let slow = h.left.join("a");
    h.stalled(&Location::local(&slow));
    h.window.dispatch(Msg::Navigate(Location::local(&slow)));
    h.wait("loading page", &|| h.page() == "loading");
    h.window
        .panel(Side::Left)
        .loading_cancel_button()
        .emit_clicked();
    h.listed(Side::Left, &h.left.clone());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_silent_read_says_it_waits_and_is_given_up() {
    let h = Harness::new("slowgiveup");
    let slow = h.left.join("a");
    h.stalled(&Location::local(&slow));
    // A question on show is not silence.
    let question = adw::Dialog::builder().title("Password").build();
    question.present(Some(&h.window));
    QUIET_SPEED.set(100);
    h.window.dispatch(Msg::Navigate(Location::local(&slow)));
    Harness::pump(Duration::from_millis(1500));
    assert!(h.window.with_active_tab(Side::Left, |tab| !tab.waiting
        && matches!(tab.load, LoadState::Loading { .. })));
    question.force_close();
    QUIET_SPEED.set(WAITING_SPEED);
    h.wait("waiting", &|| {
        h.window.with_active_tab(Side::Left, |tab| tab.waiting)
    });
    assert_eq!(h.page(), "loading");
    QUIET_SPEED.set(100);
    h.wait("given up", &|| h.page() == "error");
    let (_, description, _) = h.window.panel(Side::Left).error_page_state().unwrap();
    assert!(description.contains("No answer"), "{description}");
    // Retry reads again, and Escape returns to the error page.
    QUIET_SPEED.set(1);
    h.window.panel(Side::Left).retry_button().emit_clicked();
    h.wait("loading page", &|| h.page() == "loading");
    h.press(&["Escape"]);
    h.wait("error page", &|| h.page() == "error");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_deleted_folder_is_left_for_its_parent() {
    let h = Harness::new("gonedelete");
    let folder = h.left.join("b");
    h.go(&folder);
    std::fs::remove_dir_all(&folder).unwrap();
    h.listed(Side::Left, &h.left.clone());
    h.gone_notice();
    // Where the folder was.
    h.wait("cursor", &|| h.cursor().as_deref() == Some("c"));
    assert!(!folder.exists());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_renamed_folder_is_left_for_the_nearest_parent_that_exists() {
    let h = Harness::new("gonerename");
    let deep = h.left.join("a").join("deep");
    std::fs::create_dir(&deep).unwrap();
    h.go(&h.left.join("a"));
    h.go(&deep);
    std::fs::remove_dir(&deep).unwrap();
    std::fs::rename(h.left.join("a"), h.left.join("z")).unwrap();
    h.listed(Side::Left, &h.left.clone());
    h.gone_notice();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_folder_renamed_by_another_program_is_left_for_its_parent() {
    let h = Harness::new("gonerenameself");
    let folder = h.left.join("b");
    h.go(&folder);
    Harness::pump(Duration::from_millis(500));
    std::fs::rename(&folder, h.left.join("z")).unwrap();
    h.listed(Side::Left, &h.left.clone());
    h.gone_notice();
}

// Windows lets no program rename a folder while anything below it is watched;
// lcmd's own renames close its watchers first (the test below).
#[cfg(unix)]
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_folder_whose_parent_is_renamed_is_left_for_what_exists() {
    let h = Harness::new("gonerenameparent");
    let deep = h.left.join("a").join("deep").join("deeper");
    std::fs::create_dir_all(&deep).unwrap();
    h.go(&deep);
    Harness::pump(Duration::from_millis(500));
    // Two levels above the folder shown; nothing inside it changes.
    std::fs::rename(h.left.join("a"), h.left.join("z")).unwrap();
    h.listed(Side::Left, &h.left.clone());
    h.gone_notice();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn renaming_the_shown_folder_in_the_other_panel_is_noticed() {
    let h = Harness::new("goneownrename");
    let folder = h.left.join("b");
    h.go(&folder);
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.window.dispatch(Msg::Navigate(Location::local(&h.left)));
    h.listed(Side::Right, &h.left.clone());
    h.window.focus_active_panel();
    Harness::pump(Duration::from_millis(500));
    // "..", "a", "b".
    h.press(&["Home", "Down", "Down"]);
    h.press(&["F2"]);
    let panel = h.window.panel(Side::Right);
    h.wait("name editor", &|| panel.editing_name_cell().is_some());
    panel.editing_name_cell().unwrap().set_text("z");
    h.press(&["Return"]);
    h.wait("renamed", &|| h.left.join("z").is_dir());
    h.listed(Side::Left, &h.left.clone());
    h.gone_notice();
}

/// The left panel two levels inside `a`, the right one at `a`'s parent, F2 on
/// `a` typed to `z` there.
fn rename_above_the_other_panel(h: &Harness) {
    h.go(&h.left.join("a").join("deep").join("deeper"));
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.window.dispatch(Msg::Navigate(Location::local(&h.left)));
    h.listed(Side::Right, &h.left.clone());
    h.window.focus_active_panel();
    Harness::pump(Duration::from_millis(500));
    // "..", "a".
    h.press(&["Home", "Down"]);
    h.press(&["F2"]);
    let panel = h.window.panel(Side::Right);
    h.wait("name editor", &|| panel.editing_name_cell().is_some());
    panel.editing_name_cell().unwrap().set_text("z");
    h.press(&["Return"]);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_folder_above_the_other_panel_is_renamed_not_copied() {
    let h = Harness::new("goneaboverename");
    let deep = h.left.join("a").join("deep").join("deeper");
    std::fs::create_dir_all(&deep).unwrap();
    // A second name of a file inside: it stays the same file after a rename,
    // not after a copy.
    let link = h.left.join("link");
    std::fs::write(deep.join("file"), "old").unwrap();
    std::fs::hard_link(deep.join("file"), &link).unwrap();
    rename_above_the_other_panel(&h);
    h.wait("renamed", &|| {
        h.left.join("z").is_dir() && !h.left.join("a").exists()
    });
    std::fs::write(&link, "new").unwrap();
    let renamed = h.left.join("z").join("deep").join("deeper").join("file");
    assert_eq!(std::fs::read_to_string(renamed).unwrap(), "new");
    h.listed(Side::Left, &h.left.clone());
    h.gone_notice();
}

/// Another program in the folder: nothing is copied, and lcmd watches the
/// folder of the other panel again.
#[cfg(windows)]
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_folder_in_use_stays_and_is_watched_again() {
    let h = Harness::new("goneinuse");
    let deep = h.left.join("a").join("deep").join("deeper");
    std::fs::create_dir_all(&deep).unwrap();
    let mut holder = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep 120",
        ])
        .current_dir(h.left.join("a").join("deep"))
        .spawn()
        .unwrap();
    Harness::pump(Duration::from_secs(2));
    rename_above_the_other_panel(&h);
    let asked = || h.window.operations().test_alert();
    h.wait("the question", &|| asked().is_some());
    asked().unwrap().respond("skip");
    // Only the process this test started.
    holder.kill().unwrap();
    holder.wait().unwrap();
    assert!(!h.left.join("z").exists());
    assert!(deep.is_dir());
    Harness::pump(Duration::from_millis(500));
    std::fs::write(deep.join("new.txt"), "n").unwrap();
    h.wait("watched again", &|| h.names(Side::Left) == ["new.txt"]);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_folder_replaced_at_once_is_read_again() {
    let h = Harness::new("goneback");
    let folder = h.left.join("b");
    h.go(&folder);
    std::fs::remove_dir_all(&folder).unwrap();
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("new.txt"), "n").unwrap();
    h.wait("the new folder", &|| h.names(Side::Left) == ["new.txt"]);
    assert_eq!(h.window.location(Side::Left), Location::local(&folder));
    // And it is watched.
    Harness::pump(Duration::from_millis(1000));
    std::fs::write(folder.join("more.txt"), "m").unwrap();
    h.wait("watched", &|| h.names(Side::Left).len() == 2);
    assert!(
        !h.toasts()
            .iter()
            .any(|text| text.contains("no longer exists"))
    );
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_hidden_tab_leaves_its_deleted_folder_when_it_is_shown() {
    let h = Harness::new("gonehidden");
    let folder = h.left.join("b");
    h.go(&folder);
    h.window.dispatch(Msg::OpenTab);
    h.go(&h.left.join("c"));
    std::fs::remove_dir_all(&folder).unwrap();
    h.wait("seen", &|| {
        h.window
            .with_state(|state| state.panel(Side::Left).tabs[0].vanished)
    });
    h.window.dispatch(Msg::SelectTab {
        side: Side::Left,
        index: 0,
    });
    h.listed(Side::Left, &h.left.clone());
    h.gone_notice();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn new_folder_does_not_make_a_gone_parent_again() {
    let h = Harness::new("gonemkdir");
    let folder = h.left.join("b");
    h.go(&folder);
    h.window.operations().mkdir();
    h.wait("dialog", &|| h.window.visible_dialog().is_some());
    std::fs::remove_dir_all(&folder).unwrap();
    h.listed(Side::Left, &h.left.clone());
    h.press(&["n", "e", "w", "Return"]);
    Harness::pump(Duration::from_millis(1000));
    assert!(!folder.exists(), "the deleted folder was made again");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_deleted_archive_is_left_for_its_folder() {
    let h = Harness::new("gonearchive");
    let archive = h.left.join("pack.tar");
    let status = std::process::Command::new("tar")
        .args(["-cf"])
        .arg(&archive)
        .arg("-C")
        .arg(&h.left)
        .arg("a")
        .status()
        .unwrap();
    assert!(status.success());
    let inside = Location::Archive {
        container: Box::new(Location::local(&archive)),
        inner: lcmd_core::location::ArchivePath("a".into()),
    };
    h.window.dispatch(Msg::Navigate(inside.clone()));
    h.wait("inside", &|| {
        h.window.location(Side::Left) == inside && h.loaded(Side::Left)
    });
    std::fs::remove_file(&archive).unwrap();
    // Nothing watches an archive: a refresh finds out.
    h.window.dispatch(Msg::Refresh);
    h.listed(Side::Left, &h.left.clone());
    h.gone_notice();
}

/// With `LCMD_SHOT_DIR` set, saves the loading page (still waiting), the error
/// page of a given up read and the notice of a gone folder.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn slow_and_gone_screenshots() {
    let h = Harness::new("slowshots");
    let slow = Location::Remote {
        uri: "smb://nas.example.test/media/A folder with a rather long name of photographs".into(),
    };
    h.stalled(&slow);
    let shoot = |name: &str| {
        for (scheme, mode) in [
            (adw::ColorScheme::ForceLight, "light"),
            (adw::ColorScheme::ForceDark, "dark"),
        ] {
            adw::StyleManager::default().set_color_scheme(scheme);
            for (width, size) in [(1100, "wide"), (360, "narrow")] {
                let (Some(dir), Some(display)) = (
                    std::env::var_os("LCMD_SHOT_DIR"),
                    std::env::var_os("DISPLAY"),
                ) else {
                    continue;
                };
                h.window.set_default_size(width, 640);
                Harness::pump(Duration::from_millis(600));
                let status = std::process::Command::new("import")
                    .arg("-display")
                    .arg(display)
                    .args(["-window", "root", "-crop", &format!("{width}x640+0+0")])
                    .arg(Path::new(&dir).join(format!("{name}-{mode}-{size}.png")))
                    .status()
                    .expect("import");
                assert!(status.success(), "screenshot failed");
            }
        }
    };
    h.window.dispatch(Msg::Navigate(slow));
    h.wait("loading page", &|| h.page() == "loading");
    QUIET_SPEED.set(WAITING_SPEED);
    h.wait("waiting", &|| {
        h.window.with_active_tab(Side::Left, |tab| tab.waiting)
    });
    QUIET_SPEED.set(1);
    shoot("waiting");
    QUIET_SPEED.set(100);
    h.wait("given up", &|| h.page() == "error");
    QUIET_SPEED.set(1);
    shoot("gave-up");
    h.window.set_default_size(1100, 640);
    let folder = h.left.join("b");
    h.go(&folder);
    std::fs::remove_dir_all(&folder).unwrap();
    h.listed(Side::Left, &h.left.clone());
    h.gone_notice();
    shoot("gone");
}
