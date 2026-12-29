//! GUI tests of Copy (F5) and Move (F6) without their box: the check in the
//! box, the two settings, what still opens the box and "Copy with options".
//!
//! Each test is ignored and must run in its own process on an isolated X11
//! display.

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{AppState, Location, Msg, Side};
use libadwaita as adw;

use crate::dialogs::question_dialog::QuestionDialog;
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

fn settle() {
    pump(1, &|| false);
}

/// Light and dark screenshots of the display (with `LCMD_SHOT_DIR`).
fn shots(name: &str) {
    if std::env::var_os("LCMD_SHOT_DIR").is_none() {
        return;
    }
    let style = adw::StyleManager::default();
    crate::places::gui_tests::places_tests::screenshot(&format!("{name}-light"));
    style.set_color_scheme(adw::ColorScheme::ForceDark);
    crate::places::gui_tests::places_tests::screenshot(&format!("{name}-dark"));
    style.set_color_scheme(adw::ColorScheme::Default);
}

fn descendants(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut all = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(widget) = stack.pop() {
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            stack.push(current);
        }
        all.push(widget);
    }
    all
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
        std::fs::create_dir_all(&right).unwrap();
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(root.join("elsewhere")).unwrap();
        for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            std::fs::write(left.join(name), name).unwrap();
        }
        crate::tests::test_input::write_zip(&left.join("z.zip"), &[("member.txt", "m")]);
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
        let harness = Self {
            window,
            root,
            left,
            right,
        };
        assert!(pump(PATIENCE_SECS, &|| harness.listed(Side::Left, "d.txt")));
        harness
    }

    fn listed(&self, side: Side, name: &str) -> bool {
        self.window
            .panel(side)
            .entries()
            .iter()
            .any(|entry| entry.name.to_string_lossy() == name)
    }

    fn select(&self, name: &str) {
        self.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        let panel = self.window.panel(Side::Left);
        let selection = panel.selection();
        let index = || {
            (0..selection.n_items()).find(|&index| {
                selection
                    .item(index)
                    .and_downcast::<crate::panel::entry_object::EntryObject>()
                    .is_some_and(|object| object.name() == name)
            })
        };
        assert!(
            pump(PATIENCE_SECS, &|| index().is_some()),
            "{name} is not listed"
        );
        selection.set_selected(index().unwrap());
        panel.focus_list();
        settle();
    }

    /// Real XTEST keys.
    #[allow(clippy::unused_self)]
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        settle();
    }

    fn activate(&self, action: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.window, action, None);
        settle();
    }

    fn box_open(&self) -> bool {
        self.window.operations().test_has_form()
    }

    fn find<T: IsA<gtk::Widget>>(&self, name: &str) -> Option<T> {
        let form = self.window.operations().test_form()?;
        descendants(&form.child()?)
            .into_iter()
            .find(|widget| widget.widget_name() == name)
            .and_downcast::<T>()
    }

    /// Presses the button of the box that starts the job.
    fn submit(&self, label: &str) {
        let form = self.window.operations().test_form().expect("the box");
        descendants(form.upcast_ref())
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
            .find(|button| button.label().as_deref() == Some(label))
            .expect("button")
            .emit_clicked();
        drop(form);
        assert!(
            pump(PATIENCE_SECS, &|| !self.box_open()),
            "the box stays open"
        );
    }

    fn close_box(&self) {
        self.window.operations().close_form_for_test();
        assert!(pump(PATIENCE_SECS, &|| !self.box_open()));
    }

    fn finished(&self, path: &std::path::Path) {
        assert!(
            pump(PATIENCE_SECS, &|| path.exists()
                && self.window.operations().test_jobs_idle()),
            "{} was not made",
            path.display()
        );
        settle();
    }

    fn setting(&self) -> (bool, bool) {
        let config = self.window.config_snapshot();
        (config.file_ops.confirm_copy, config.file_ops.confirm_move)
    }

    fn set(&self, key: &str, value: bool) {
        self.window.save_config_setting(key, &value).unwrap();
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_check_saves_on_confirm_only_and_f5_then_copies_at_once() {
    let h = Harness::new("quickcopy");
    assert_eq!(h.setting(), (true, true));
    h.select("a.txt");
    h.press(&["F5"]);
    let check: gtk::CheckButton = h.find("transfer-dont-ask").expect("the check");
    assert!(!check.is_active());
    assert_eq!(
        check.label().as_deref(),
        Some("Always copy to the other panel and don't ask again")
    );
    shots("transfer-box-check");
    h.window.set_default_size(360, 640);
    settle();
    assert!(h.window.operations().test_form().unwrap().width() <= 360);
    shots("transfer-box-check-360");
    h.window.set_default_size(1100, 700);
    settle();

    // Cancel forgets the check.
    check.set_active(true);
    h.close_box();
    assert_eq!(h.setting(), (true, true));

    h.press(&["F5"]);
    h.find::<gtk::CheckButton>("transfer-dont-ask")
        .unwrap()
        .set_active(true);
    h.submit("Copy");
    h.finished(&h.right.join("a.txt"));
    assert_eq!(h.setting(), (false, true), "copy only");

    h.select("b.txt");
    h.press(&["F5"]);
    assert!(!h.box_open());
    h.finished(&h.right.join("b.txt"));
    assert!(h.left.join("b.txt").exists());
    // Undo works as after the box.
    h.activate("undo");
    assert!(pump(PATIENCE_SECS, &|| !h.right.join("b.txt").exists()
        || h.window.visible_dialog().is_some()));

    // Move still asks.
    h.select("c.txt");
    h.press(&["F6"]);
    assert!(h.box_open());
    h.close_box();

    // "Copy with options" opens the box once, without the check, and leaves
    // the setting alone.
    h.activate("copy-options");
    assert!(h.box_open());
    assert!(h.find::<gtk::CheckButton>("transfer-dont-ask").is_none());
    h.close_box();
    assert_eq!(h.setting(), (false, true));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn move_has_its_own_setting_and_both_may_be_off() {
    let h = Harness::new("quickmove");
    h.select("a.txt");
    h.press(&["F6"]);
    let check: gtk::CheckButton = h.find("transfer-dont-ask").expect("the check");
    assert_eq!(
        check.label().as_deref(),
        Some("Always move to the other panel and don't ask again")
    );
    check.set_active(true);
    h.submit("Move");
    h.finished(&h.right.join("a.txt"));
    assert_eq!(h.setting(), (true, false), "move only");

    h.select("b.txt");
    h.press(&["F6"]);
    assert!(!h.box_open());
    h.finished(&h.right.join("b.txt"));
    assert!(!h.left.join("b.txt").exists());
    h.select("c.txt");
    h.press(&["F5"]);
    assert!(h.box_open(), "copy still asks");
    h.close_box();

    h.set("file_ops.confirm_copy", false);
    h.select("c.txt");
    h.press(&["F5"]);
    assert!(!h.box_open());
    h.finished(&h.right.join("c.txt"));
    h.activate("move-options");
    assert!(h.box_open());
    h.close_box();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn a_typed_target_holds_for_one_copy_only() {
    let h = Harness::new("quicktyped");
    let elsewhere = h.root.join("elsewhere");
    h.select("a.txt");
    h.press(&["F5"]);
    h.find::<gtk::Entry>("transfer-target")
        .unwrap()
        .set_text(&elsewhere.to_string_lossy());
    h.find::<gtk::CheckButton>("transfer-dont-ask")
        .unwrap()
        .set_active(true);
    h.submit("Copy");
    h.finished(&elsewhere.join("a.txt"));
    assert!(!h.right.join("a.txt").exists());

    h.select("b.txt");
    h.press(&["F5"]);
    assert!(!h.box_open());
    h.finished(&h.right.join("b.txt"));
    assert!(!elsewhere.join("b.txt").exists());
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn an_existing_file_is_still_asked_about() {
    let h = Harness::new("quickconflict");
    h.set("file_ops.confirm_copy", false);
    std::fs::write(h.right.join("a.txt"), "other").unwrap();
    h.select("a.txt");
    h.press(&["F5"]);
    assert!(pump(PATIENCE_SECS, &|| h
        .window
        .visible_dialog()
        .is_some_and(|dialog| dialog.is::<QuestionDialog>())));
    assert_eq!(
        std::fs::read_to_string(h.right.join("a.txt")).unwrap(),
        "other"
    );
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn what_cannot_go_at_once_still_opens_the_box() {
    let h = Harness::new("quickbox");
    h.set("file_ops.confirm_copy", false);
    h.set("file_ops.confirm_move", false);
    let opens = |what: &str, key: &str| {
        h.press(&[key]);
        assert!(h.box_open(), "{what}");
        assert!(
            h.find::<gtk::CheckButton>("transfer-dont-ask").is_none(),
            "{what}"
        );
        h.close_box();
    };

    // The other panel is not on screen.
    h.window.layout().set_visible_panels("left");
    h.select("a.txt");
    opens("one panel", "F5");
    h.window.layout().set_visible_panels("both");

    // The folder of the other panel is gone.
    std::fs::remove_dir(&h.right).unwrap();
    h.select("a.txt");
    if h.window.location(Side::Right) == Location::local(&h.right) {
        opens("no folder", "F5");
        assert!(!h.right.exists(), "no file took the folder's name");
    }
    std::fs::create_dir_all(&h.right).unwrap();

    // Both panels in the same folder.
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.window.dispatch(Msg::Navigate(Location::local(&h.left)));
    assert!(pump(PATIENCE_SECS, &|| h.listed(Side::Right, "a.txt")));
    h.select("a.txt");
    opens("same folder", "F5");
    opens("same folder", "F6");

    // Out of an archive.
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.window.dispatch(Msg::Navigate(Location::local(&h.right)));
    settle();
    h.select("z.zip");
    h.press(&["Return"]);
    assert!(pump(PATIENCE_SECS, &|| h.listed(Side::Left, "member.txt")));
    h.select("member.txt");
    opens("out of an archive", "F5");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preferences_bring_each_box_back() {
    let h = Harness::new("quickprefs");
    h.set("file_ops.confirm_copy", false);
    h.set("file_ops.confirm_move", false);
    let (close, root) = crate::settings::test_open_page(&h.window, "file-operations");
    settle();
    let row = |title: &str| {
        descendants(&root)
            .into_iter()
            .filter_map(|widget| widget.downcast::<adw::SwitchRow>().ok())
            .find(|row| row.title() == title)
            .unwrap_or_else(|| panic!("no row {title}"))
    };
    shots("transfer-preferences");
    assert!(!row("Confirm before copying").is_active());
    row("Confirm before copying").set_active(true);
    settle();
    assert_eq!(h.setting(), (true, false));
    row("Confirm before moving").set_active(true);
    settle();
    assert_eq!(h.setting(), (true, true));
    close();
    settle();
    h.select("a.txt");
    h.press(&["F5"]);
    assert!(h.box_open());
}
