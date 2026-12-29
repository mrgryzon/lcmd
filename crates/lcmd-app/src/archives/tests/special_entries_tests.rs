//! GUI tests of special entries (devices, FIFOs) of an archive: they get their
//! own icon, and Enter and F3 explain why they cannot be opened. A hard link to
//! an earlier file of the archive is that file.
//! Ignored: each runs in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};
use libadwaita::prelude::AdwApplicationWindowExt;

use crate::window::{LcmdWindow, WindowOptions};

const MESSAGE: &str = "Special files and hard links inside archives cannot be opened.";
const LINK_MESSAGE: &str = "Links inside archives cannot be opened; open their target instead.";

/// One 512-byte ustar header of an entry of type `kind` named `name`.
fn tar_header(name: &str, kind: u8, link: &str, size: usize) -> Vec<u8> {
    let mut header = vec![0_u8; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[100..107].copy_from_slice(b"0000644");
    header[108..115].copy_from_slice(b"0001750");
    header[116..123].copy_from_slice(b"0001750");
    header[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
    header[136..147].copy_from_slice(b"14000000000");
    header[148..156].copy_from_slice(b"        ");
    header[156] = kind;
    header[157..157 + link.len()].copy_from_slice(link.as_bytes());
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let sum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
    header[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
    header
}

/// A TAR with a file, a FIFO, a hard link to the file and a symbolic link.
fn special_tar() -> Vec<u8> {
    let mut tar = tar_header("real.txt", b'0', "", 5);
    let mut data = b"hello".to_vec();
    data.resize(512, 0);
    tar.extend(data);
    tar.extend(tar_header("pipe", b'6', "", 0));
    tar.extend(tar_header("hard", b'1', "real.txt", 0));
    tar.extend(tar_header("sym", b'2', "real.txt", 0));
    tar.extend(vec![0_u8; 1024]);
    tar
}

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    _app: libadwaita::Application,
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
        let _ = std::fs::remove_dir_all(&directory);
        let left = directory.join("left");
        let right = directory.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let archive = left.join("special.tar");
        std::fs::write(&archive, special_tar()).unwrap();
        let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&left), Location::local(&right)),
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
            directory,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
        harness.window.dispatch(Msg::Navigate(Location::Archive {
            container: Box::new(Location::local(&archive)),
            inner: lcmd_core::location::ArchivePath(PathBuf::new()),
        }));
        harness.wait("archive listing", &|| {
            harness
                .window
                .panel(Side::Left)
                .entries()
                .iter()
                .any(|entry| entry.name == "hard")
        });
        harness.window.panel(Side::Left).view().grab_focus();
        harness
    }

    fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + PATIENCE;
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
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

    fn row(&self, name: &str) -> (u32, crate::panel::EntryObject) {
        let selection = self.window.panel(Side::Left).selection();
        (0..selection.n_items())
            .filter_map(|index| {
                selection
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
                    .map(|row| (index, row))
            })
            .find(|(_, row)| row.name() == name)
            .unwrap_or_else(|| panic!("no row {name}"))
    }

    fn select(&self, name: &str) {
        let (index, _) = self.row(name);
        let panel = self.window.panel(Side::Left);
        panel.selection().set_selected(index);
        panel.focus_cursor_row();
    }

    fn wait_toast(&self) {
        self.wait_toast_with(MESSAGE);
    }

    fn wait_toast_with(&self, message: &str) {
        self.wait("the notice", &|| self.toasts().iter().any(|t| t == message));
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn icon_names(row: &crate::panel::EntryObject) -> Vec<String> {
    row.icon()
        .and_downcast::<gio::ThemedIcon>()
        .map(|icon| icon.names().iter().map(ToString::to_string).collect())
        .unwrap_or_default()
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn special_entries_of_an_archive_have_their_own_icon_and_kind() {
    let h = Harness::new("specialicons");
    let (_, row) = h.row("pipe");
    assert_eq!(row.kind(), "special");
    assert_eq!(
        icon_names(&row).first().map(String::as_str),
        Some(crate::panel::entry_object::SPECIAL_ICON),
    );
    // A hard link to a file of the archive is listed as that file.
    let (_, row) = h.row("hard");
    assert_eq!(row.kind(), "file");
    // Ordinary files, hard links and links keep theirs.
    for name in ["real.txt", "hard", "sym"] {
        let (_, row) = h.row(name);
        assert!(
            !icon_names(&row).contains(&crate::panel::entry_object::SPECIAL_ICON.to_owned()),
            "{name}"
        );
    }
    // The theme has the icon: the row does not fall back to the generic one.
    let theme = gtk::IconTheme::for_display(&gtk::prelude::WidgetExt::display(&h.window));
    assert!(theme.has_icon(crate::panel::entry_object::SPECIAL_ICON));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn enter_on_a_special_file_of_an_archive_explains_why_it_does_not_open() {
    let h = Harness::new("specialenter");
    h.select("pipe");
    h.window.activate_selected();
    h.wait_toast();
    // Nothing was extracted or asked.
    assert!(h.window.visible_dialog().is_none());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn f3_on_a_special_file_of_an_archive_explains_why_it_does_not_open() {
    let h = Harness::new("specialview");
    h.select("pipe");
    crate::viewer::viewer_integration::open_viewer(&h.window);
    h.wait_toast();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn enter_on_a_link_of_an_archive_explains_instead_of_copying() {
    let h = Harness::new("linkenter");
    h.select("sym");
    h.window.activate_selected();
    h.wait_toast_with(LINK_MESSAGE);
    // Not the copy error, no question, still in the archive.
    assert!(
        !h.toasts().iter().any(|t| t.contains("not copied")),
        "{:?}",
        h.toasts()
    );
    assert!(h.window.visible_dialog().is_none());
    assert!(matches!(
        h.window.location(Side::Left),
        Location::Archive { .. }
    ));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn f3_on_a_link_of_an_archive_explains_why_it_does_not_open() {
    let h = Harness::new("linkview");
    h.select("sym");
    crate::viewer::viewer_integration::open_viewer(&h.window);
    h.wait_toast_with(LINK_MESSAGE);
}

/// With `LCMD_SHOT_DIR` set, saves the archive listing in both colour schemes.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn special_entries_screenshots() {
    let h = Harness::new("specialshots");
    for (scheme, name) in [
        (libadwaita::ColorScheme::ForceLight, "light"),
        (libadwaita::ColorScheme::ForceDark, "dark"),
    ] {
        libadwaita::StyleManager::default().set_color_scheme(scheme);
        h.select("pipe");
        glib::MainContext::default().iteration(false);
        let (Some(dir), Some(display)) = (
            std::env::var_os("LCMD_SHOT_DIR"),
            std::env::var_os("DISPLAY"),
        ) else {
            return;
        };
        let end = Instant::now() + Duration::from_millis(800);
        while Instant::now() < end {
            while glib::MainContext::default().iteration(false) {}
            std::thread::sleep(Duration::from_millis(10));
        }
        let status = std::process::Command::new("import")
            .arg("-display")
            .arg(display)
            .args(["-window", "root"])
            .arg(std::path::Path::new(&dir).join(format!("special-entries-{name}.png")))
            .status()
            .expect("import");
        assert!(status.success(), "screenshot failed");
    }
}
