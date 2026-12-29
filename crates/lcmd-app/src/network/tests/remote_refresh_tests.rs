//! GUI tests: a panel showing a remote folder that sends no change
//! notifications (like `GVfs` sftp) is reloaded after a copy into it and after a
//! delete in it. The remote location is a made-up URI scheme served from a
//! local folder, so no network is involved; nothing watches it.
//! Ignored: it must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    io::Write,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{
    AppState, CancelToken, ConfigStore, Entry, LocalVfs, Location, Msg, ReadSeek, Side, Vfs,
    VfsCaps, VfsError, WriteOpts,
};

use crate::window::{LcmdWindow, WindowOptions};

const SCHEME: &str = "lcmd-test-sftp";

/// Serves `lcmd-test-sftp:///<absolute path>` from the local file system.
struct MappedVfs(LocalVfs, VfsCaps);

impl MappedVfs {
    fn local(location: &Location) -> Result<Location, VfsError> {
        match location {
            Location::Remote { uri } => uri
                .strip_prefix(&format!("{SCHEME}://"))
                .map(Location::local)
                .ok_or(VfsError::Unsupported),
            _ => Err(VfsError::Unsupported),
        }
    }

    fn remote(entry: Entry) -> Entry {
        let mut entry = entry;
        if let Location::Local(path) = &entry.location {
            entry.location = Location::Remote {
                uri: format!("{SCHEME}://{}", path.display()),
            };
        }
        entry
    }
}

impl Vfs for MappedVfs {
    fn capabilities(&self) -> VfsCaps {
        self.1
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        self.0
            .read_dir(&Self::local(location)?, cancel, &mut |entries| {
                sink(entries.into_iter().map(Self::remote).collect());
            })
    }
    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        self.0.stat(&Self::local(location)?).map(Self::remote)
    }
    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        self.0.open_read(&Self::local(location)?)
    }
    fn open_write(
        &self,
        location: &Location,
        opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        self.0.open_write(&Self::local(location)?, opts)
    }
    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        self.0.create_dir(&Self::local(location)?)
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        self.0.remove(&Self::local(location)?, recursive)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        self.0.rename(&Self::local(from)?, &Self::local(to)?)
    }
}

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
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

    fn names(&self, side: Side) -> Vec<String> {
        let mut names: Vec<String> = self
            .window
            .panel(side)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn select(&self, side: Side, name: &str) {
        self.window.dispatch(Msg::SwitchActiveTo(side));
        let panel = self.window.panel(side);
        let position = || {
            (0..panel.selection().n_items()).find(|&index| {
                panel
                    .selection()
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .is_some_and(|row| row.name() == name)
            })
        };
        self.wait(name, &|| position().is_some());
        panel.selection().set_selected(position().unwrap());
    }
}

const ALL: VfsCaps = VfsCaps::READ
    .union(VfsCaps::WRITE)
    .union(VfsCaps::REMOVE)
    .union(VfsCaps::CREATE_DIR)
    .union(VfsCaps::RENAME);

fn harness(root: &Path, remote: &Location) -> Harness {
    harness_with(root, remote, ALL)
}

/// A window whose remote location can do `caps`.
fn harness_with(root: &Path, remote: &Location, caps: VfsCaps) -> Harness {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = libadwaita::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.remoterefresh")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    std::fs::create_dir_all(root.join("config")).unwrap();
    let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &app,
        AppState::new(Location::local(root.join("local")), remote.clone()),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window
        .registry()
        .register_scheme(SCHEME, Arc::new(MappedVfs(LocalVfs, caps)));
    // The first listing ran before the scheme was routed: list it again.
    window.dispatch(Msg::SwitchActiveTo(Side::Right));
    window.dispatch(Msg::Refresh);
    window.set_default_size(1100, 800);
    window.present();
    Harness {
        window,
        directory: root.to_path_buf(),
        _app: app,
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn remote_panel_reloads_after_copy_into_it_and_delete_in_it() {
    let root = std::env::temp_dir().join(format!("lcmd-remote-refresh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("local")).unwrap();
    std::fs::create_dir_all(root.join("remote")).unwrap();
    std::fs::write(root.join("local/new.txt"), b"new").unwrap();
    std::fs::write(root.join("remote/old.txt"), b"old").unwrap();
    let remote = Location::Remote {
        uri: format!("{SCHEME}://{}", root.join("remote").display()),
    };
    assert!(!crate::window::remote_is_watched(&format!(
        "{SCHEME}://{}",
        root.join("remote").display()
    )));
    let h = harness(&root, &remote);
    h.wait("window mapped", &|| h.window.is_mapped());
    h.wait("remote listing", &|| h.names(Side::Right) == ["old.txt"]);
    let ops = h.window.operations().clone();

    // Copy from the local panel into the remote one.
    h.select(Side::Left, "new.txt");
    gio::prelude::ActionGroupExt::activate_action(&h.window, "copy", None);
    h.wait("copy dialog", &|| ops.test_has_form());
    ops.test_submit_copy();
    h.wait("file copied", &|| root.join("remote/new.txt").exists());
    h.wait("remote panel shows the copy", &|| {
        h.names(Side::Right) == ["new.txt", "old.txt"]
    });

    // Delete in the remote panel.
    h.select(Side::Right, "old.txt");
    gio::prelude::ActionGroupExt::activate_action(&h.window, "delete", None);
    h.wait("delete confirmation", &|| ops.test_has_alert());
    ops.test_confirm_delete();
    h.wait("file deleted", &|| !root.join("remote/old.txt").exists());
    h.wait("remote panel dropped the deleted file", &|| {
        h.names(Side::Right) == ["new.txt"]
    });

    h.window.close();
    let _ = std::fs::remove_dir_all(&h.directory);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn remote_folder_can_be_created_and_background_tab_reloads() {
    let root = std::env::temp_dir().join(format!("lcmd-remote-mkdir-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("local")).unwrap();
    std::fs::create_dir_all(root.join("remote")).unwrap();
    std::fs::write(root.join("local/new.txt"), b"new").unwrap();
    std::fs::write(root.join("remote/old.txt"), b"old").unwrap();
    let remote = Location::Remote {
        uri: format!("{SCHEME}://{}", root.join("remote").display()),
    };
    let h = harness(&root, &remote);
    h.wait("window mapped", &|| h.window.is_mapped());
    h.wait("remote listing", &|| h.names(Side::Right) == ["old.txt"]);
    let ops = h.window.operations().clone();

    // A second tab of the same remote folder; the first one is hidden now.
    h.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    h.window.dispatch(Msg::OpenTab);
    h.wait("second tab listed", &|| h.names(Side::Right) == ["old.txt"]);

    // F7 in the remote folder asks for a name and creates the folder there.
    gio::prelude::ActionGroupExt::activate_action(&h.window, "mkdir", None);
    h.wait("mkdir dialog", &|| ops.test_has_form());
    let form = ops.test_form().unwrap();
    gtk_entry(form.upcast_ref()).set_text("made/inner");
    ops.test_submit_form("Create");
    h.wait("folders created", &|| {
        root.join("remote/made/inner").is_dir()
    });
    h.wait("remote panel shows the folder", &|| {
        h.names(Side::Right) == ["made", "old.txt"]
    });

    // The hidden tab is reloaded too: it shows the folder when selected.
    h.window.dispatch(Msg::SelectTab {
        side: Side::Right,
        index: 0,
    });
    h.wait("hidden tab shown", &|| {
        h.names(Side::Right) == ["made", "old.txt"]
    });

    h.window.close();
    let _ = std::fs::remove_dir_all(&h.directory);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn remote_context_menu_greys_what_the_location_cannot_do() {
    let root = std::env::temp_dir().join(format!("lcmd-remote-menu-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("local")).unwrap();
    std::fs::create_dir_all(root.join("remote")).unwrap();
    std::fs::write(root.join("remote/old.txt"), b"old").unwrap();
    let remote = Location::Remote {
        uri: format!("{SCHEME}://{}", root.join("remote").display()),
    };
    let h = harness_with(&root, &remote, VfsCaps::READ);
    h.wait("window mapped", &|| h.window.is_mapped());
    h.wait("remote listing", &|| h.names(Side::Right) == ["old.txt"]);
    h.wait("location info", &|| {
        h.window.panel_fs_info(Side::Right).is_some()
    });
    h.select(Side::Right, "old.txt");
    let entry = h.window.panel(Side::Right).selected_entry().unwrap();
    let menu = h
        .window
        .interactions()
        .show_context_menu(Side::Right, Some(&entry), (10.0, 10.0))
        .expect("a menu");
    let model = menu.menu_model().unwrap();
    let mut actions = Vec::new();
    for section in 0..model.n_items() {
        let items = model.item_link(section, gio::MENU_LINK_SECTION).unwrap();
        for index in 0..items.n_items() {
            if let Some(action) = items
                .item_attribute_value(index, "action", None)
                .and_then(|value| value.str().map(str::to_owned))
            {
                actions.push(action);
            }
        }
    }
    for wanted in ["win.context-rename", "win.context-delete"] {
        assert!(actions.iter().any(|a| a == wanted), "{actions:?}");
    }
    for missing in ["win.context-change-attributes", "win.context-trash"] {
        assert!(!actions.iter().any(|a| a == missing), "{actions:?}");
    }
    let enabled = |name: &str| gio::prelude::ActionGroupExt::is_action_enabled(&h.window, name);
    for name in ["context-rename", "context-delete", "rename", "delete"] {
        h.wait(name, &|| !enabled(name));
    }
    menu.popdown();

    h.window.close();
    let _ = std::fs::remove_dir_all(&h.directory);
}

fn gtk_entry(widget: &gtk::Widget) -> gtk::Entry {
    let mut stack = vec![widget.clone()];
    while let Some(widget) = stack.pop() {
        if let Ok(entry) = widget.clone().downcast::<gtk::Entry>() {
            return entry;
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            stack.push(current);
        }
    }
    panic!("no entry in the dialog");
}
