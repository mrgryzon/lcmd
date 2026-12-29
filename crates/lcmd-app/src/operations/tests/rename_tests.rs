//! GUI tests of the merged Rename command: F2 and Shift+F6 edit the name in
//! place (also in Brief view), and a keymap saved for the former "Rename
//! inline" command applies to Rename.
//!
//! Each test is ignored and must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE_SECS;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::{AppState, Location, Msg, Side};
use libadwaita as adw;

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

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
}

impl Harness {
    /// A window on a folder with a.txt, b.txt and c.txt; `config` is the
    /// content of a config file written before it opens.
    fn new(id: &str, config: Option<&str>) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let application = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        application.register(None::<&gio::Cancellable>).unwrap();
        let data_home =
            PathBuf::from(std::env::var("XDG_DATA_HOME").expect("isolated XDG_DATA_HOME required"));
        assert!(
            !data_home.as_os_str().is_empty() && !data_home.ends_with(".local/share"),
            "XDG_DATA_HOME must be isolated"
        );
        let root = data_home.join(format!("{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(left.join(name), name).unwrap();
        }
        let config_dir = root.join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        if let Some(config) = config {
            std::fs::write(config_dir.join("lcmd.toml"), config).unwrap();
        }
        let store = lcmd_core::ConfigStore::open(Some(&config_dir)).unwrap();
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
        assert!(harness.wait(&|| harness.window.panel(Side::Left).entries().len() >= 3));
        harness
    }

    #[allow(clippy::unused_self)]
    fn wait(&self, done: &dyn Fn() -> bool) -> bool {
        pump(PATIENCE_SECS, done)
    }

    fn select(&self, name: &str) {
        let panel = self.window.panel(Side::Left);
        let selection = panel.selection();
        let object_name = |index: u32| {
            selection
                .item(index)
                .and_downcast::<crate::panel::entry_object::EntryObject>()
                .and_then(|object| object.entry())
                .map(|entry| entry.name.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let index = (0..selection.n_items())
            .find(|index| object_name(*index) == name)
            .unwrap();
        selection.set_selected(index);
        panel.focus_list();
        pump(1, &|| false);
    }

    #[allow(clippy::unused_self)]
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        pump(1, &|| false);
    }

    fn editing(&self) -> bool {
        self.window.panel(Side::Left).editing_name_cell().is_some()
    }

    fn finish(self) {
        self.window.close();
        std::fs::remove_dir_all(self.root).unwrap();
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn f2_and_shift_f6_edit_the_name_in_place_in_full_view() {
    let h = Harness::new("renamefull", None);
    for keys in [["F2"], ["Shift_L+F6"]] {
        h.select("b.txt");
        h.press(&keys);
        assert!(h.wait(&|| h.editing()), "{keys:?}");
        h.press(&["Escape"]);
        assert!(h.wait(&|| !h.editing()));
    }
    h.finish();
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn shift_f6_edits_in_place_in_brief_view() {
    let h = Harness::new("renamebrief", None);
    h.window.dispatch(Msg::SetViewMode("brief".into()));
    assert!(h.wait(&|| h.window.panel(Side::Left).is_brief()));
    h.select("b.txt");
    h.press(&["Shift_L+F6"]);
    assert!(h.wait(&|| h.editing()));
    h.press(&["n", "e", "w", "Return"]);
    assert!(
        h.wait(&|| h.root.join("left/new.txt").exists() && !h.root.join("left/b.txt").exists())
    );
    h.finish();
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn keys_saved_for_rename_inline_apply_to_rename() {
    let h = Harness::new(
        "renamekeymap",
        Some("version = 4\n[keymap.bindings]\n'file.rename-inline' = ['<Control>j']\n"),
    );
    assert_eq!(
        h.window
            .config_snapshot()
            .keymap
            .bindings
            .get("file.rename"),
        Some(&vec!["<Control>j".to_owned()])
    );
    h.select("b.txt");
    h.press(&["Control_L+j"]);
    assert!(h.wait(&|| h.editing()));
    h.press(&["Escape"]);
    assert!(h.wait(&|| !h.editing()));
    // The customised keys replace the defaults.
    h.press(&["F2"]);
    pump(1, &|| false);
    assert!(!h.editing());
    h.finish();
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn leaving_the_name_editor_for_the_other_panel_stays_there() {
    let h = Harness::new("renameleave", None);
    std::fs::write(h.root.join("right/old.txt"), "old").unwrap();
    let right = h.window.panel(Side::Right);
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.window.dispatch(Msg::Refresh);
    assert!(h.wait(&|| right.entries().len() == 1));
    right.selection().set_selected(0);
    right.focus_list();
    pump(1, &|| false);
    assert!(right.begin_rename());
    assert!(h.wait(&|| right.editing_name_cell().is_some()));
    right.editing_name_cell().unwrap().set_text("new.txt");
    // What a press in the other panel does: it takes the focus, which commits
    // the name.
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.window.panel(Side::Left).focus_list();
    assert!(h.wait(&|| h.root.join("right/new.txt").exists()));
    // The cursor of the panel left behind follows the new name ...
    assert!(h.wait(&|| {
        right
            .selected_entry()
            .is_some_and(|entry| entry.name.to_string_lossy() == "new.txt")
    }));
    pump(1, &|| false);
    // ... but the keys stay with the panel the user went to.
    assert_eq!(h.window.active(), Side::Left);
    assert!(h.window.panel(Side::Left).list_has_focus());
    h.finish();
}
