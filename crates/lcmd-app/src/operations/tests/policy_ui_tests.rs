//! GUI tests of the operation policy in the UI: commands the file system does not
//! allow are insensitive, a shortcut explains why with a toast, and nothing starts.
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{
    AppState, ConfigStore, Entry, FsInfo, Location, Msg, ReadOnlyReason, Side, Vfs, VfsCaps,
};
use libadwaita::prelude::AdwDialogExt;

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    left: PathBuf,
    _right: PathBuf,
    _app: libadwaita::Application,
}

/// The local file system, described as a read-only mount.
struct ReadOnlyMount(lcmd_core::LocalVfs);

impl Vfs for ReadOnlyMount {
    fn capabilities(&self) -> VfsCaps {
        self.0.capabilities()
    }
    fn info(&self, location: &Location) -> FsInfo {
        let mut info = self.0.info(location);
        info.label = "Local file system (ext4)".into();
        info.read_only = Some(ReadOnlyReason::Mount);
        info.caps -= VfsCaps::WRITE
            | VfsCaps::REMOVE
            | VfsCaps::RENAME
            | VfsCaps::CREATE_DIR
            | VfsCaps::TRASH
            | VfsCaps::MOVE;
        info
    }
    fn read_dir(
        &self,
        location: &Location,
        cancel: &lcmd_core::CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), lcmd_core::VfsError> {
        self.0.read_dir(location, cancel, sink)
    }
    fn stat(&self, location: &Location) -> Result<Entry, lcmd_core::VfsError> {
        self.0.stat(location)
    }
    fn open_read(
        &self,
        location: &Location,
    ) -> Result<Box<dyn lcmd_core::ReadSeek + Send>, lcmd_core::VfsError> {
        self.0.open_read(location)
    }
    fn open_write(
        &self,
        location: &Location,
        opts: lcmd_core::vfs::WriteOpts,
    ) -> Result<Box<dyn std::io::Write + Send>, lcmd_core::VfsError> {
        self.0.open_write(location, opts)
    }
    fn create_dir(&self, location: &Location) -> Result<(), lcmd_core::VfsError> {
        self.0.create_dir(location)
    }
    fn remove(&self, location: &Location, recursive: bool) -> Result<(), lcmd_core::VfsError> {
        self.0.remove(location, recursive)
    }
    fn rename(&self, from: &Location, to: &Location) -> Result<(), lcmd_core::VfsError> {
        self.0.rename(from, to)
    }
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
        let left = directory.join("left");
        let right = directory.join("right");
        for root in [&left, &right] {
            std::fs::create_dir_all(root.join("aaa")).unwrap();
            std::fs::write(root.join("zzz.txt"), "x").unwrap();
        }
        crate::tests::test_input::write_zip(
            &left.join("test.zip"),
            &[("guide.txt", "hello"), ("docs/a.txt", "a")],
        );
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let state = AppState::new(Location::local(&left), Location::local(&right));
        let window = LcmdWindow::new(
            &app,
            state,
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
            left,
            _right: right,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("both listings and infos", &|| {
            [Side::Left, Side::Right].iter().all(|side| {
                harness.window.panel(*side).entries().len() >= 2
                    && harness.window.panel_fs_info(*side).is_some()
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

    /// Real XTEST keys.
    fn press(&self, keys: &[&str]) {
        let status = crate::tests::test_input::command("send_keys")
            .args(keys)
            .status()
            .expect("python3");
        assert!(status.success(), "key injection failed");
        Self::pump(Duration::from_millis(300));
    }

    fn enabled(&self, action: &str) -> bool {
        self.window
            .lookup_action(action)
            .unwrap_or_else(|| panic!("no action {action}"))
            .is_enabled()
    }

    /// The text of every label inside the window's toasts.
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

    fn enter_zip(&self) {
        self.window.dispatch(Msg::Navigate(Location::Archive {
            container: Box::new(Location::local(self.left.join("test.zip"))),
            inner: lcmd_core::location::ArchivePath(PathBuf::new()),
        }));
        self.wait("archive listing and info", &|| {
            self.window.panel_fs_info(Side::Left).is_some()
                && self
                    .window
                    .panel(Side::Left)
                    .entries()
                    .iter()
                    .any(|entry| entry.name == "guide.txt")
        });
        // The panel must have focus for plain function keys.
        self.window.panel(Side::Left).view().grab_focus();
        Self::pump(Duration::from_millis(200));
    }
}

/// Refused in an archive panel (master refused or failed late); deleting members
/// of a ZIP stays possible.
const WRITING: &[&str] = &["mkdir", "move", "rename", "clipboard-cut", "pack"];

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn writing_commands_are_insensitive_in_a_zip_and_shortcuts_explain_why() {
    let harness = Harness::new("policyziptoast");
    for action in WRITING.iter().chain(&[
        "delete",
        "delete-permanent",
        "copy",
        "unpack",
        "test-archive",
    ]) {
        assert!(harness.enabled(action), "{action} in a plain folder");
    }
    harness.enter_zip();
    for action in WRITING {
        assert!(!harness.enabled(action), "{action} inside a ZIP");
    }
    // Reading out of the archive stays possible.
    for action in [
        "copy",
        "view",
        "unpack",
        "test-archive",
        "clipboard-copy",
        "delete",
        "delete-permanent",
    ] {
        assert!(harness.enabled(action), "{action} inside a ZIP");
    }
    assert_eq!(
        harness
            .window
            .action_denial("mkdir")
            .map(|denial| denial.reason),
        Some("Folders cannot be created inside archives".to_owned())
    );

    harness.press(&["F7"]);
    assert!(
        harness
            .toasts()
            .iter()
            .any(|t| t == "Folders cannot be created inside archives"),
        "toasts: {:?}",
        harness.toasts()
    );
    assert!(
        harness.window.operations().test_jobs_idle(),
        "F7 started a job"
    );
    harness.press(&["F6"]);
    assert!(
        harness.window.operations().test_jobs_idle(),
        "F6 started a job"
    );

    // Back in a folder everything returns.
    harness
        .window
        .dispatch(Msg::Navigate(Location::local(&harness.left)));
    harness.wait("left folder info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
            && harness.window.location(Side::Left) == Location::local(&harness.left)
    });
    for action in WRITING {
        harness.wait(action, &|| harness.enabled(action));
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn buttons_show_the_reason_as_tooltip_while_denied() {
    let harness = Harness::new("policyziptooltip");
    harness.enter_zip();
    let bar = harness.window.function_key_bar().expect("function key bar");
    let mut buttons = Vec::new();
    let mut child = bar.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Some(button) = widget.downcast_ref::<gtk::Button>() {
            buttons.push(button.clone());
        }
    }
    let delete = buttons
        .iter()
        .find(|button| button.action_name().as_deref() == Some("win.mkdir"))
        .expect("F7 button");
    assert!(!delete.is_sensitive());
    assert_eq!(
        delete.tooltip_text().as_deref(),
        Some("New folder: Folders cannot be created inside archives")
    );
    let copy = buttons
        .iter()
        .find(|button| button.action_name().as_deref() == Some("win.copy"))
        .expect("F5 button");
    assert!(copy.is_sensitive());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_read_only_mount_shows_the_mount_reason() {
    let harness = Harness::new("policymount");
    harness.window.registry().register(
        Location::local(&harness.left),
        Arc::new(ReadOnlyMount(lcmd_core::LocalVfs)),
    );
    harness.window.dispatch(Msg::Refresh);
    harness.wait("read-only info", &|| !harness.enabled("mkdir"));
    assert!(!harness.enabled("delete"));
    assert!(harness.enabled("copy"), "copying out of a read-only mount");
    harness.window.panel(Side::Left).view().grab_focus();
    harness.press(&["F7"]);
    assert!(
        harness
            .toasts()
            .iter()
            .any(|t| t == "This folder is on a read-only mount (ext4)"),
        "toasts: {:?}",
        harness.toasts()
    );
    assert!(harness.window.operations().test_jobs_idle());
}

fn screenshot(name: &str) {
    let (Some(dir), Some(display)) = (
        std::env::var_os("LCMD_SHOT_DIR"),
        std::env::var_os("DISPLAY"),
    ) else {
        return;
    };
    Harness::pump(Duration::from_millis(500));
    let status = std::process::Command::new("import")
        .arg("-display")
        .arg(display)
        .args(["-window", "root"])
        .arg(std::path::Path::new(&dir).join(name))
        .status()
        .expect("import");
    assert!(status.success(), "screenshot failed");
}

/// With `LCMD_SHOT_DIR` set, saves the toast and the open menu in both colour
/// schemes (docs and review); otherwise only checks that the menu opens.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn policy_screenshots() {
    let harness = Harness::new("policyshots");
    harness.enter_zip();
    for (scheme, name) in [
        (libadwaita::ColorScheme::ForceLight, "light"),
        (libadwaita::ColorScheme::ForceDark, "dark"),
    ] {
        libadwaita::StyleManager::default().set_color_scheme(scheme);
        harness.window.panel(Side::Left).view().grab_focus();
        harness.press(&["F7"]);
        assert!(
            harness
                .toasts()
                .iter()
                .any(|t| t == "Folders cannot be created inside archives")
        );
        screenshot(&format!("policy-toast-{name}.png"));
        Harness::pump(Duration::from_secs(5));
        harness.window.show_main_menu();
        Harness::pump(Duration::from_millis(500));
        // Open the first submenu (Files) to show the greyed items.
        harness.press(&["Up", "Right"]);
        screenshot(&format!("policy-menu-{name}.png"));
        harness.press(&["Escape"]);
    }
}

/// Master allowed deleting members from a ZIP (the `DeleteFromZip` job): F8 still
/// asks, then removes the member from the archive file.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn f8_in_a_zip_still_deletes_a_member() {
    let harness = Harness::new("policyzipdelete");
    harness.enter_zip();
    harness.press(&["Down", "Down"]);
    assert_eq!(
        harness
            .window
            .panel(Side::Left)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned()),
        Some("guide.txt".to_owned())
    );
    assert!(harness.enabled("delete"));
    harness.press(&["F8"]);
    assert!(
        harness.toasts().is_empty(),
        "toasts: {:?}",
        harness.toasts()
    );
    harness.window.operations().test_confirm_delete();
    harness.wait("member removed from the listing", &|| {
        !harness
            .window
            .panel(Side::Left)
            .entries()
            .iter()
            .any(|entry| entry.name == "guide.txt")
    });
    let names = crate::tests::test_input::zip_names(&harness.left.join("test.zip")).join(" ");
    assert!(!names.contains("guide.txt"), "archive members: {names}");
    assert!(names.contains("docs/a.txt"), "archive members: {names}");
}

/// A file (or hard link to `link`) as a TAR archive stores it.
fn tar_member(name: &str, link: Option<&str>, data: &[u8]) -> Vec<u8> {
    let mut header = vec![0_u8; 512];
    let mut put = |at: usize, text: &str| {
        header[at..at + text.len()].copy_from_slice(text.as_bytes());
    };
    put(0, name);
    put(100, "0000644");
    put(108, "0000000");
    put(116, "0000000");
    put(124, &format!("{:011o}", data.len()));
    put(136, "14524770400");
    put(148, "        ");
    put(156, if link.is_some() { "1" } else { "0" });
    put(157, link.unwrap_or_default());
    put(257, "ustar  ");
    let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
    header[148..156].copy_from_slice(format!("{sum:07o}\0").as_bytes());
    header.extend_from_slice(data);
    header.resize(header.len().next_multiple_of(512), 0);
    header
}

/// F8 in a TAR asks and deletes as in a ZIP; a hard link to the file keeps its
/// content.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn f8_in_a_tar_deletes_a_member() {
    let harness = Harness::new("policytardelete");
    let archive = harness.left.join("test.tar");
    let bytes = [
        tar_member("guide.txt", None, b"hello"),
        tar_member("linked.txt", Some("guide.txt"), b""),
        vec![0; 1024],
    ];
    std::fs::write(&archive, bytes.concat()).unwrap();
    harness.window.dispatch(Msg::Navigate(Location::Archive {
        container: Box::new(Location::local(&archive)),
        inner: lcmd_core::location::ArchivePath(PathBuf::new()),
    }));
    let names = || -> Vec<String> {
        harness
            .window
            .panel(Side::Left)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    };
    harness.wait("the archive listed", &|| {
        names().iter().any(|name| name == "guide.txt")
            && harness
                .window
                .panel_fs_info(Side::Left)
                .is_some_and(|info| info.kind.as_str() == "archive/tar")
    });
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["Home", "Down"]);
    assert_eq!(
        harness
            .window
            .panel(Side::Left)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned()),
        Some("guide.txt".to_owned())
    );
    assert!(harness.enabled("delete"));
    harness.press(&["F8"]);
    assert!(
        harness.toasts().is_empty(),
        "toasts: {:?}",
        harness.toasts()
    );
    harness.window.operations().test_confirm_delete();
    harness.wait("member removed from the listing", &|| {
        let names = names();
        names.iter().any(|name| name == "linked.txt")
            && !names.iter().any(|name| name == "guide.txt")
    });
    let expected = [tar_member("linked.txt", None, b"hello"), vec![0; 1024]];
    assert_eq!(std::fs::read(&archive).unwrap(), expected.concat());
}

/// Copying into a ZIP shown in the other panel adds the file (`AddToArchive`) and
/// the other panel's listing shows it afterwards.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn f5_into_a_zip_refreshes_the_zip_panel() {
    let harness = Harness::new("policyzipadd");
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.window.dispatch(Msg::Navigate(Location::Archive {
        container: Box::new(Location::local(harness.left.join("test.zip"))),
        inner: lcmd_core::location::ArchivePath(PathBuf::new()),
    }));
    harness.wait("zip in the right panel", &|| {
        harness
            .window
            .panel(Side::Right)
            .entries()
            .iter()
            .any(|entry| entry.name == "guide.txt")
            && harness.window.panel_fs_info(Side::Right).is_some()
    });
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.window.panel(Side::Left).view().grab_focus();
    Harness::pump(Duration::from_millis(200));
    harness.press(&["Down", "Down", "Down"]);
    assert_eq!(
        harness
            .window
            .panel(Side::Left)
            .selected_entry()
            .map(|entry| entry.name.to_string_lossy().into_owned()),
        Some("zzz.txt".to_owned())
    );
    assert!(harness.enabled("copy"));
    harness.press(&["F5"]);
    harness.wait("file added to the zip panel", &|| {
        harness
            .window
            .panel(Side::Right)
            .entries()
            .iter()
            .any(|entry| entry.name == "zzz.txt")
    });
    // The count is in the message once.
    harness.wait("the result toast", &|| {
        harness
            .toasts()
            .iter()
            .any(|toast| toast == "Added to archive · 1 item")
    });
}

/// Copying a file into a ZIP or TAR that has one of that name asks, showing the
/// member's place, size and date; a policy chosen in Preferences answers.
fn f5_asks_before_replacing_a_member(id: &str, tar: bool) {
    let harness = Harness::new(id);
    let archive = harness
        .left
        .join(if tar { "taken.tar" } else { "taken.zip" });
    let members = [("zzz.txt", "the old one"), ("keep.txt", "keep")];
    if tar {
        crate::tests::test_input::write_tar(&archive, &members);
    } else {
        crate::tests::test_input::write_zip(&archive, &members);
    }
    let inside = |name: &str| Location::Archive {
        container: Box::new(Location::local(&archive)),
        inner: lcmd_core::location::ArchivePath(name.into()),
    };
    let content = |name: &str| {
        let mut text = String::new();
        std::io::Read::read_to_string(
            &mut lcmd_core::vfs::ArchiveVfs::default()
                .open_read(&inside(name))
                .unwrap(),
            &mut text,
        )
        .unwrap();
        text
    };
    let operations = harness.window.operations();
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.window.dispatch(Msg::Navigate(inside("")));
    harness.wait("archive in the right panel", &|| {
        harness
            .window
            .panel(Side::Right)
            .entries()
            .iter()
            .any(|entry| entry.name == "keep.txt")
            && harness.window.panel_fs_info(Side::Right).is_some()
    });
    let source = Location::local(harness.left.join("zzz.txt"));
    let f5 = || {
        harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        harness.window.panel(Side::Left).select_location(&source);
        harness.window.panel(Side::Left).focus_list();
        Harness::pump(Duration::from_millis(200));
        harness.press(&["F5"]);
    };

    let before = std::fs::read(&archive).unwrap();
    f5();
    harness.wait("conflict question", &|| {
        operations.test_question().is_some()
    });
    let question = operations.test_question().unwrap();
    let mut texts = Vec::new();
    let mut widgets = vec![question.clone().upcast::<gtk::Widget>()];
    while let Some(widget) = widgets.pop() {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            texts.push(label.text().to_string());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            widgets.push(current);
        }
    }
    let shown = |text: &str| texts.iter().any(|label| label.contains(text));
    assert!(shown("“zzz.txt” already exists"), "{texts:?}");
    assert!(shown(&inside("zzz.txt").to_string()), "{texts:?}");
    assert!(shown(&source.to_string()), "{texts:?}");
    assert!(shown("11 "), "{texts:?}");
    assert!(!shown("Metadata unavailable"), "{texts:?}");
    screenshot(&format!("{id}.png"));
    question.emit_by_name::<()>("response", &[&"skip"]);
    question.close();
    harness.wait("job done", &|| {
        operations.test_question().is_none() && operations.test_jobs_idle()
    });
    assert_eq!(std::fs::read(&archive).unwrap(), before);

    f5();
    harness.wait("second question", &|| operations.test_question().is_some());
    let question = operations.test_question().unwrap();
    question.emit_by_name::<()>("response", &[&"overwrite"]);
    question.close();
    harness.wait("replaced", &|| {
        operations.test_jobs_idle() && std::fs::read(&archive).unwrap() != before
    });
    assert_eq!(content("zzz.txt"), "x");
    assert_eq!(content("keep.txt"), "keep");

    // F5 into an archive has no dialog: the preference is the choice.
    harness
        .window
        .save_config_setting("file_ops.conflict_policy", &"rename")
        .unwrap();
    f5();
    harness.wait("added under a new name", &|| {
        harness
            .window
            .panel(Side::Right)
            .entries()
            .iter()
            .any(|entry| entry.name == "zzz (1).txt")
    });
    assert!(operations.test_question().is_none());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn f5_asks_before_replacing_a_zip_member() {
    f5_asks_before_replacing_a_member("policyzipask", false);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn f5_asks_before_replacing_a_tar_member() {
    f5_asks_before_replacing_a_member("policytarask", true);
}
