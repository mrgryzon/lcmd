//! GUI test of the "Browse inside" command (`file.browse-inside`, action
//! `enter-archive`): run from the command palette on a plain text file (a
//! notice says it is not an archive or disk image, nothing opens) and on a ZIP
//! whose name says nothing (recognised by content, opened as a folder); after
//! the command is rebound, the old Ctrl+PgDn does nothing and the new key
//! opens it. And of Enter and Unpack on a file that is an archive only for a
//! plugin. Ignored: each GUI test runs in its own process on an isolated X11
//! display.

use crate::tests::patience::PATIENCE;
use std::{borrow::Cow, cell::RefCell, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use gtk::prelude::*;
use lcmd_core::vfs::archive::{
    ArchiveFormat, ArchiveInput, IndexBuilder, Member, OpenContext, Probe, Suffixes,
};
use lcmd_core::{AppState, ConfigStore, Location, Side};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

fn pump(duration: Duration) {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + duration;
    while std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn pump_until(what: &str, predicate: &dyn Fn() -> bool) {
    let deadline = std::time::Instant::now() + PATIENCE;
    while !predicate() && std::time::Instant::now() < deadline {
        pump(Duration::from_millis(20));
    }
    assert!(predicate(), "timed out waiting for {what}");
}

fn press(keys: &[&str]) {
    let status = crate::tests::test_input::command("send_keys")
        .args(keys)
        .status()
        .expect("python3");
    assert!(status.success(), "key injection failed");
    pump(Duration::from_millis(250));
}

fn names(window: &LcmdWindow) -> Vec<String> {
    window
        .state_snapshot()
        .panel(Side::Left)
        .active_tab()
        .visible_entries()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect()
}

fn select(window: &LcmdWindow, name: &str) {
    let panel = window.panel(Side::Left);
    let index = (0..panel.selection().n_items())
        .find(|&index| {
            panel
                .selection()
                .item(index)
                .and_downcast::<crate::panel::EntryObject>()
                .is_some_and(|row| row.name() == name)
        })
        .unwrap_or_else(|| panic!("row {name}"));
    panel.selection().set_selected(index);
}

fn toasts(window: &LcmdWindow) -> Vec<String> {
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
    collect(window.upcast_ref(), false, &mut found);
    found
}

/// Runs "Browse inside" from the command palette, with real keys.
fn run_from_palette(window: &LcmdWindow) {
    press(&["Control_L+Shift_L+p"]);
    pump_until("palette", &|| {
        crate::commands::command_palette::view().is_some_and(|view| view.visible)
    });
    pump(Duration::from_millis(300));
    for word in ["browse", "space", "inside"] {
        if word == "space" {
            press(&["space"]);
        } else {
            for character in word.chars() {
                press(&[&character.to_string()]);
            }
        }
    }
    let view = crate::commands::command_palette::view().expect("palette is open");
    assert_eq!(view.rows[0].0, "file.browse-inside", "{:?}", view.rows);
    press(&["Return"]);
    pump_until("palette closed", &|| {
        crate::commands::command_palette::view().is_none()
    });
    let _ = window;
}

fn application(id: &str) -> adw::Application {
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    app
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn browse_inside_runs_from_the_palette_and_follows_a_rebinding() {
    let app = application("browseinside");
    let directory: PathBuf =
        std::env::temp_dir().join(format!("lcmd-browse-inside-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(directory.join("config")).unwrap();
    let files = directory.join("files");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(files.join("notes.txt"), "just text").unwrap();
    // A ZIP that nothing in its name says is one.
    crate::tests::test_input::write_zip(&files.join("data.bin"), &[("inside.txt", "member")]);

    let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let mut config = store.config().clone();
    config
        .keymap
        .bindings
        .insert("file.browse-inside".to_owned(), vec!["<Alt>j".to_owned()]);
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&files), Location::local(&files)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    pump_until("listing", &|| {
        names(&window).contains(&"notes.txt".to_owned())
    });
    window.focus_active_panel();
    pump(Duration::from_millis(300));

    // A plain text file: nothing recognises it, a notice says so.
    select(&window, "notes.txt");
    run_from_palette(&window);
    pump_until("the notice", &|| {
        toasts(&window)
            .iter()
            .any(|text| text == "Not an archive or disk image")
    });
    assert_eq!(window.location(Side::Left), Location::local(&files));

    // The file recognised by content opens like a folder.
    select(&window, "data.bin");
    run_from_palette(&window);
    pump_until("the members", &|| {
        names(&window).contains(&"inside.txt".to_owned())
    });
    assert!(matches!(
        window.location(Side::Left),
        Location::Archive { .. }
    ));

    // Rebound: the old fixed key does nothing, the new one opens it.
    window.dispatch(lcmd_core::Msg::Navigate(Location::local(&files)));
    pump_until("the folder again", &|| {
        names(&window).contains(&"data.bin".to_owned())
    });
    window.focus_active_panel();
    select(&window, "data.bin");
    press(&["Control_L+Page_Down"]);
    pump(Duration::from_millis(600));
    assert_eq!(
        window.location(Side::Left),
        Location::local(&files),
        "Ctrl+PgDn is no longer bound"
    );
    press(&["Alt_L+j"]);
    pump_until("the members after the new key", &|| {
        names(&window).contains(&"inside.txt".to_owned())
    });
    let _ = std::fs::remove_dir_all(&directory);
}

/// What a plugin adds, without one: archives with one empty member.
struct OneMember;

impl ArchiveFormat for OneMember {
    fn kind(&self) -> lcmd_core::FsKind {
        lcmd_core::FsKind::from_static("archive/plugin/test/one")
    }

    fn label(&self) -> Cow<'static, str> {
        "One member".into()
    }

    fn suffixes(&self) -> Suffixes<'_> {
        Suffixes::Static(&[".onemember"])
    }

    fn detect(&self, probe: &Probe<'_>) -> bool {
        probe.has_suffix(".onemember")
    }

    fn is_plugin(&self) -> bool {
        true
    }

    fn index(
        &self,
        _: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), lcmd_core::VfsError> {
        builder.add(b"member.txt", Member::file(0), 0)
    }

    fn open_member(
        &self,
        _: ArchiveInput<'_>,
        _: &Member,
        _: &OpenContext<'_>,
    ) -> std::io::Result<Box<dyn std::io::Read + Send>> {
        Ok(Box::new(std::io::empty()))
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn enter_and_unpack_know_the_archives_of_plugins() {
    let app = application("pluginarchive");
    let directory: PathBuf =
        std::env::temp_dir().join(format!("lcmd-plugin-archive-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(directory.join("config")).unwrap();
    let files = directory.join("files");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(files.join("a.onemember"), "anything").unwrap();
    let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(&files), Location::local(&files)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config: store.config().clone(),
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    pump_until("listing", &|| {
        names(&window).contains(&"a.onemember".to_owned())
    });
    select(&window, "a.onemember");
    pump(Duration::from_millis(200));
    assert!(!crate::operations::unpack_available(&window));
    window
        .registry()
        .set_plugin_formats(vec![Arc::new(OneMember)]);
    assert!(crate::operations::unpack_available(&window));
    window.activate_selected();
    pump_until("the members", &|| names(&window) == ["member.txt"]);
    let _ = std::fs::remove_dir_all(&directory);
}
