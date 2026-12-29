//! GUI tests of the properties editor: the pages, the permission controls and
//! the job they submit, the discard confirmation and screenshots.
//! Ignored: each must run in its own process on an isolated X11 display.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Entry, Location, Msg, Side};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    root: PathBuf,
    left: PathBuf,
    _app: adw::Application,
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
    let mut body = kind.to_vec();
    body.extend_from_slice(data);
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc32(&body).to_be_bytes());
    out
}

/// A 4 × 3 PNG.
/// A minimal 64-bit little-endian ELF header: an x86-64 executable.
fn elf() -> Vec<u8> {
    let mut out = b"\x7fELF\x02\x01\x01".to_vec();
    out.resize(64, 0);
    out[16..18].copy_from_slice(&2_u16.to_le_bytes());
    out[18..20].copy_from_slice(&62_u16.to_le_bytes());
    out
}

fn png() -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&4_u32.to_be_bytes());
    ihdr.extend_from_slice(&3_u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    out.extend(png_chunk(b"IHDR", &ihdr));
    out.extend(png_chunk(
        b"IDAT",
        &[0x78, 0x9C, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01],
    ));
    out.extend(png_chunk(b"IEND", &[]));
    out
}

/// One second of 16-bit stereo silence at 44.1 kHz.
fn wav() -> Vec<u8> {
    let data_len: u32 = 176_400;
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&44_100_u32.to_le_bytes());
    out.extend_from_slice(&176_400_u32.to_le_bytes());
    out.extend_from_slice(&4_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend(std::iter::repeat_n(0, data_len as usize));
    out
}

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn mode_of(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

impl Harness {
    fn new(id: &str) -> Self {
        Self::with_config(id, "")
    }

    fn with_config(id: &str, config_text: &str) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        for dir in [left.join("aaa/sub"), left.join("tree/sub"), right.clone()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(left.join("aaa/one.bin"), vec![1; 3000]).unwrap();
        std::fs::write(left.join("aaa/sub/two.bin"), vec![2; 2000]).unwrap();
        for (name, mode) in [("bbb.txt", 0o644), ("ccc.txt", 0o600), ("zzz.txt", 0o755)] {
            std::fs::write(left.join(name), "hello").unwrap();
            chmod(&left.join(name), mode);
        }
        for name in ["tree/f1.txt", "tree/sub/f2.txt"] {
            std::fs::write(left.join(name), "x").unwrap();
            chmod(&left.join(name), 0o644);
        }
        chmod(&left.join("tree"), 0o755);
        chmod(&left.join("tree/sub"), 0o755);
        std::fs::write(left.join("pic.png"), png()).unwrap();
        std::fs::write(left.join("tone.wav"), wav()).unwrap();
        std::fs::write(left.join("tool"), elf()).unwrap();
        crate::tests::test_input::write_zip(&left.join("test.zip"), &[("guide.txt", "hello")]);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("config").join("lcmd.toml"), config_text).unwrap();
        let store = ConfigStore::open(Some(&root.join("config"))).unwrap();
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
            root,
            left,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        harness.wait("listing and info", &|| {
            harness.window.panel(Side::Left).entries().len() >= 5
                && harness.window.panel_fs_info(Side::Left).is_some()
        });
        harness.window.panel(Side::Left).focus_list();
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

    fn entry(&self, name: &str) -> Entry {
        self.wait(&format!("{name} listed"), &|| {
            self.window
                .panel(Side::Left)
                .entries()
                .iter()
                .any(|entry| entry.name == name)
        });
        self.window
            .panel(Side::Left)
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| (**entry).clone())
            .unwrap()
    }

    fn cursor_on(&self, name: &str) {
        let entry = self.entry(name);
        self.window
            .panel(Side::Left)
            .select_location(&entry.location);
        Self::pump(Duration::from_millis(100));
    }

    fn mark(&self, names: &[&str]) {
        for name in names {
            self.cursor_on(name);
            let entry = self.entry(name);
            self.window.dispatch(Msg::ToggleMarkEntry(entry.key()));
        }
    }

    /// The open properties editor, if any.
    fn dialog(&self) -> Option<adw::Dialog> {
        self.window
            .visible_dialog()
            .filter(|dialog| dialog.widget_name() == "properties-dialog")
    }

    /// Opens the editor on the page for the marked items or the cursor item.
    fn open(&self, page: crate::properties::Page) -> adw::Dialog {
        self.window.interactions().open_properties(page);
        self.wait("properties editor", &|| self.dialog().is_some());
        Self::pump(Duration::from_millis(300));
        self.dialog().unwrap()
    }

    fn find<T: IsA<gtk::Widget>>(&self, name: &str) -> T {
        self.wait(&format!("widget {name}"), &|| {
            self.try_find::<T>(name).is_some()
        });
        self.try_find(name).unwrap()
    }

    fn try_find<T: IsA<gtk::Widget>>(&self, name: &str) -> Option<T> {
        let dialog = self.window.visible_dialog()?;
        let mut pending = vec![dialog.upcast::<gtk::Widget>()];
        while let Some(widget) = pending.pop() {
            if widget.widget_name() == name
                && let Ok(found) = widget.clone().downcast::<T>()
            {
                return Some(found);
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                child = current.next_sibling();
                pending.push(current);
            }
        }
        None
    }

    /// Every label and entry text under the open dialog.
    fn texts(&self) -> Vec<String> {
        fn walk(widget: &gtk::Widget, out: &mut Vec<String>) {
            if let Some(label) = widget.downcast_ref::<gtk::Label>() {
                out.push(label.text().to_string());
            }
            if let Some(editable) = widget.dynamic_cast_ref::<gtk::Editable>() {
                out.push(editable.text().to_string());
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                walk(&current, out);
                child = current.next_sibling();
            }
        }
        let mut out = Vec::new();
        if let Some(dialog) = self.window.visible_dialog() {
            walk(dialog.upcast_ref(), &mut out);
        }
        out
    }

    fn row_text(&self, name: &str) -> String {
        self.find::<adw::ActionRow>(name)
            .subtitle()
            .map(|text| text.to_string())
            .unwrap_or_default()
    }

    fn check(&self, mask: u32) -> gtk::CheckButton {
        self.find(&format!("properties-bit-{mask:04o}"))
    }

    fn entry_row(&self, name: &str) -> adw::EntryRow {
        self.find(name)
    }

    fn apply(&self) {
        let apply = self.find::<gtk::Button>("properties-apply");
        assert!(apply.is_sensitive(), "Apply is enabled");
        apply.emit_clicked();
        self.wait("editor closed", &|| self.dialog().is_none());
    }

    fn wait_mode(&self, name: &str, mode: u32) {
        let path = self.left.join(name);
        self.wait(&format!("mode of {name}"), &|| mode_of(&path) == mode);
    }

    fn show_page(&self, name: &str) {
        self.find::<adw::ViewStack>("properties-stack")
            .set_visible_child_name(name);
        Self::pump(Duration::from_millis(300));
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

use crate::properties::Page;

fn current_page(h: &Harness) -> String {
    h.find::<adw::ViewStack>("properties-stack")
        .visible_child_name()
        .map(|name| name.to_string())
        .unwrap_or_default()
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn opens_from_alt_return_and_from_the_context_menu() {
    let h = Harness::new("propsopen");
    h.cursor_on("bbb.txt");
    h.press(&["Alt_L+Return"]);
    h.wait("editor from Alt+Return", &|| h.dialog().is_some());
    assert_eq!(current_page(&h), "general");
    assert!(h.texts().iter().any(|text| text == "bbb.txt"));
    // Nothing edited: Escape closes without asking.
    h.press(&["Escape"]);
    h.wait("editor closed after Alt+Return", &|| h.dialog().is_none());

    for (item, page) in [
        ("Properties", "general"),
        ("Change attributes", "permissions"),
    ] {
        let popover_open = |h: &Harness| h.window.interactions().context_popover().is_some();
        h.window.interactions().activate(match item {
            "Properties" => "context-properties",
            _ => "context-change-attributes",
        });
        h.wait("editor from the menu action", &|| h.dialog().is_some());
        assert_eq!(current_page(&h), page, "{item}");
        assert!(!popover_open(&h));
        Harness::pump(Duration::from_millis(500));
        h.press(&["Escape"]);
        h.wait("editor closed", &|| h.dialog().is_none());
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn general_shows_type_dates_and_the_size_in_the_chosen_units() {
    let h = Harness::with_config("propsgeneral", "[general]\nsize_units = \"si\"\n");
    h.cursor_on("pic.png");
    h.open(Page::General);
    let size = h.row_text("properties-size");
    let bytes = std::fs::metadata(h.left.join("pic.png")).unwrap().len();
    assert!(size.contains(&format!("{bytes} bytes")), "{size}");
    h.cursor_on("bbb.txt");
    h.press(&["Escape"]);
    h.wait("editor closed", &|| h.dialog().is_none());
    h.open(Page::General);
    assert_eq!(h.row_text("properties-size"), "5 bytes");
    let texts = h.texts();
    assert!(
        texts.iter().any(|t| t == "Plain text document"),
        "{texts:?}"
    );
    assert!(texts.iter().any(|t| t == "text/plain"), "{texts:?}");
    assert!(
        texts
            .iter()
            .any(|t| t.starts_with(&h.left.to_string_lossy().into_owned())),
        "{texts:?}"
    );
    assert!(!texts.iter().any(|t| t == "Unknown"), "{texts:?}");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn general_computes_a_folder_size_asynchronously() {
    let h = Harness::with_config("propsfolder", "[general]\nsize_units = \"si\"\n");
    h.cursor_on("aaa");
    h.open(Page::General);
    h.wait("size calculated", &|| {
        h.row_text("properties-size").contains("5000 bytes")
    });
    assert!(
        h.row_text("properties-size").contains("5.00 kB"),
        "{}",
        h.row_text("properties-size")
    );
    assert_eq!(
        h.row_text("properties-contents"),
        "2 files and 1 folder inside"
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn unix_bits_apply_and_the_text_forms_stay_in_sync() {
    let h = Harness::new("propsbits");
    h.cursor_on("bbb.txt");
    h.open(Page::Permissions);
    let octal = h.entry_row("properties-octal");
    let symbolic = h.entry_row("properties-symbolic-mode");
    assert_eq!(octal.text(), "0644");
    assert_eq!(symbolic.text(), "rw-r--r--");
    assert!(!h.find::<gtk::Button>("properties-apply").is_sensitive());

    h.check(0o020).activate();
    assert_eq!(octal.text(), "0664");
    assert_eq!(symbolic.text(), "rw-rw-r--");
    assert!(h.find::<gtk::Button>("properties-apply").is_sensitive());

    octal.set_text("0600");
    assert!(!h.check(0o040).is_active());
    assert!(!h.check(0o004).is_active());
    assert_eq!(symbolic.text(), "rw-------");

    symbolic.set_text("rwxr-x---");
    assert_eq!(octal.text(), "0750");
    assert!(h.check(0o100).is_active());
    h.apply();
    h.wait_mode("bbb.txt", 0o750);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn several_items_show_mixed_bits_and_change_only_what_was_edited() {
    let h = Harness::new("propsmixed");
    h.mark(&["bbb.txt", "zzz.txt"]);
    h.open(Page::Permissions);
    assert!(h.check(0o100).is_inconsistent(), "owner execute differs");
    assert!(h.check(0o400).is_active() && !h.check(0o400).is_inconsistent());
    assert!(!h.entry_row("properties-octal").is_sensitive());
    h.check(0o002).activate();
    // A click on a mixed bit sets it for all.
    h.check(0o100).activate();
    assert!(h.check(0o100).is_active() && !h.check(0o100).is_inconsistent());
    h.apply();
    h.wait_mode("bbb.txt", 0o746);
    h.wait_mode("zzz.txt", 0o757);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn mixed_bits_left_alone_keep_each_files_own_value() {
    let h = Harness::new("propskeep");
    h.mark(&["bbb.txt", "zzz.txt"]);
    h.open(Page::Permissions);
    h.check(0o002).activate();
    h.apply();
    h.wait_mode("bbb.txt", 0o646);
    h.wait_mode("zzz.txt", 0o757);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn recursion_files_only_changes_files_and_not_folders() {
    let h = Harness::new("propsrecurse");
    h.cursor_on("tree");
    h.open(Page::Permissions);
    let apply_to = h.find::<adw::ComboRow>("properties-recursion");
    assert_eq!(
        apply_to.subtitle().as_deref(),
        Some("Only the selected items"),
        "the row names the chosen reach"
    );
    apply_to.set_selected(2);
    assert_eq!(apply_to.subtitle().as_deref(), Some("Contained files only"));
    h.check(0o020).activate();
    h.apply();
    h.wait_mode("tree/f1.txt", 0o664);
    h.wait_mode("tree/sub/f2.txt", 0o664);
    // The selected folder gets the change itself; the inner one is left.
    h.wait_mode("tree", 0o775);
    assert_eq!(mode_of(&h.left.join("tree/sub")), 0o755);
}

fn other_group() -> Option<(u32, u32)> {
    let output = std::process::Command::new("id").arg("-G").output().ok()?;
    let ids: Vec<u32> = String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .filter_map(|id| id.parse().ok())
        .collect();
    let own = std::fs::metadata(".").ok()?.gid();
    ids.into_iter().find(|id| *id != own).map(|id| (own, id))
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_group_can_be_changed_to_one_of_the_users_groups() {
    let Some((_, other)) = other_group() else {
        eprintln!("skipped: the user has only one group");
        return;
    };
    let h = Harness::new("propsgroup");
    h.cursor_on("bbb.txt");
    h.open(Page::Permissions);
    let group = h.find::<adw::ComboRow>("properties-group");
    h.wait("accounts loaded", &|| group.is_sensitive());
    let model = group.model().and_downcast::<gtk::StringList>().unwrap();
    let wanted = format!("({other})");
    let index = (0..model.n_items())
        .find(|index| {
            model
                .string(*index)
                .is_some_and(|text| text.ends_with(&wanted) || text.as_str() == other.to_string())
        })
        .expect("the other group is listed");
    group.set_selected(index);
    h.apply();
    let path = h.left.join("bbb.txt");
    h.wait("group changed", &|| {
        std::fs::metadata(&path).unwrap().gid() == other
    });
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_owner_control_is_insensitive_with_the_reason_for_a_normal_user() {
    let output = std::process::Command::new("id").arg("-u").output().unwrap();
    let uid: u32 = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .unwrap();
    assert_ne!(uid, 0, "the tests must not run as root");
    let h = Harness::new("propsowner");
    h.cursor_on("bbb.txt");
    h.open(Page::Permissions);
    let owner = h.find::<adw::ComboRow>("properties-owner");
    h.wait("reason shown", &|| {
        h.texts()
            .iter()
            .any(|text| text.contains("Only an administrator can change the owner"))
    });
    assert!(!owner.is_sensitive());
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn archive_entries_explain_why_there_are_no_permissions() {
    let h = Harness::new("propszip");
    h.window.dispatch(Msg::Navigate(Location::Archive {
        container: Box::new(Location::local(h.left.join("test.zip"))),
        inner: lcmd_core::location::ArchivePath(PathBuf::new()),
    }));
    h.wait("archive listing", &|| {
        h.window.panel_fs_info(Side::Left).is_some()
            && h.window
                .panel(Side::Left)
                .entries()
                .iter()
                .any(|entry| entry.name == "guide.txt")
    });
    h.cursor_on("guide.txt");
    h.open(Page::Permissions);
    let reason = h.row_text("properties-no-permissions");
    assert_ne!(reason, "");
    assert!(
        h.try_find::<gtk::CheckButton>("properties-bit-0400")
            .is_none()
    );
    assert!(!h.find::<gtk::Button>("properties-apply").is_sensitive());
}

/// The permissions a disk image or a TAR archive stores are shown as text,
/// read-only.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn stored_permissions_of_images_and_archives_are_shown_read_only() {
    let h = Harness::new("propsimage");
    let enter = |archive: &str, folder: &str, name: &str| {
        h.window.dispatch(Msg::Navigate(Location::Archive {
            container: Box::new(Location::local(h.left.join(archive))),
            inner: lcmd_core::location::ArchivePath(PathBuf::from(folder)),
        }));
        h.wait("archive listing", &|| {
            h.window.panel_fs_info(Side::Left).is_some()
                && h.window
                    .panel(Side::Left)
                    .entries()
                    .iter()
                    .any(|entry| entry.name == name)
        });
        h.cursor_on(name);
        h.open(Page::Permissions);
        assert!(
            h.try_find::<adw::ActionRow>("properties-no-permissions")
                .is_none()
        );
        assert!(
            h.try_find::<gtk::CheckButton>("properties-bit-0400")
                .is_none()
        );
        assert!(!h.find::<gtk::Button>("properties-apply").is_sensitive());
    };
    let close = || {
        h.press(&["Escape"]);
        h.wait("editor closed", &|| h.dialog().is_none());
    };
    let mut image = Vec::new();
    std::io::Read::read_to_end(
        &mut lcmd_core::vfs::archive::Codec::Zstd
            .decoder(Box::new(std::io::Cursor::new(
                include_bytes!("../../../../lcmd-formats/tests/fixtures/vdisk/ext-mbr.img.zst")
                    .to_vec(),
            )))
            .unwrap(),
        &mut image,
    )
    .unwrap();
    std::fs::write(h.left.join("disk.img"), image).unwrap();
    enter("disk.img", "Partition 3 – ext4 – 3 MiB", "script.sh");
    assert_eq!(
        h.row_text("properties-reported-owner-access"),
        "Read, Write, Execute"
    );
    assert_eq!(
        h.row_text("properties-reported-others-access"),
        "Read, Execute"
    );
    assert_eq!(h.row_text("properties-reported-octal"), "0755");
    assert_eq!(h.row_text("properties-reported-letters"), "rwxr-xr-x");
    assert!(
        h.row_text("properties-reported-owner")
            .parse::<u32>()
            .is_ok()
    );
    close();
    // The names a TAR archive stores.
    let mut header = [0_u8; 512];
    for (at, text) in [
        (0, "tool.sh"),
        (100, "0004710"),
        (108, "0001750"),
        (116, "0000144"),
        (124, "00000000000"),
        (136, "00000000000"),
        (148, "        "),
        (156, "0"),
        (257, "ustar\x0000"),
        (265, "anna"),
        (297, "users"),
    ] {
        header[at..at + text.len()].copy_from_slice(text.as_bytes());
    }
    let sum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
    header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let mut tar = header.to_vec();
    tar.resize(3 * 512, 0);
    std::fs::write(h.left.join("tools.tar"), tar).unwrap();
    enter("tools.tar", "", "tool.sh");
    assert_eq!(h.row_text("properties-reported-owner"), "anna (1000)");
    assert_eq!(h.row_text("properties-reported-group"), "users (100)");
    assert_eq!(h.row_text("properties-reported-group-access"), "Execute");
    assert_eq!(h.row_text("properties-reported-others-access"), "None");
    assert_eq!(h.row_text("properties-reported-special"), "Set user ID");
    if std::env::var_os("LCMD_SHOT_DIR").is_some() {
        for (scheme, name) in [
            (adw::ColorScheme::ForceLight, "light"),
            (adw::ColorScheme::ForceDark, "dark"),
        ] {
            adw::StyleManager::default().set_color_scheme(scheme);
            screenshot(&format!("properties-stored-permissions-{name}.png"));
        }
    }
    close();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn details_show_image_audio_and_executable_metadata() {
    let h = Harness::new("propsdetails");
    h.cursor_on("pic.png");
    h.open(Page::General);
    Harness::pump(Duration::from_secs(2));
    assert!(h.texts().iter().any(|t| t == "4 × 3"), "{:?}", h.texts());
    h.press(&["Escape"]);
    h.wait("editor closed", &|| h.dialog().is_none());
    h.cursor_on("tone.wav");
    h.open(Page::General);
    h.wait("duration", &|| h.texts().iter().any(|t| t == "0:01"));
    h.press(&["Escape"]);
    h.wait("editor closed", &|| h.dialog().is_none());
    h.cursor_on("tool");
    h.open(Page::General);
    h.wait("architecture", &|| h.texts().iter().any(|t| t == "x86-64"));
    assert!(h.texts().iter().any(|t| t == "Linking"), "{:?}", h.texts());
    h.press(&["Escape"]);
    h.wait("editor closed", &|| h.dialog().is_none());
    // A file without extractable metadata has no Details page.
    h.cursor_on("test.zip");
    h.open(Page::General);
    Harness::pump(Duration::from_millis(500));
    let stack = h.find::<adw::ViewStack>("properties-stack");
    assert!(
        !stack
            .page(&stack.child_by_name("details").unwrap())
            .is_visible()
    );
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn escape_with_unapplied_changes_asks_to_discard() {
    let h = Harness::new("propsdiscard");
    h.cursor_on("bbb.txt");
    h.open(Page::Permissions);
    h.check(0o020).activate();
    h.press(&["Escape"]);
    let alert = h.window.visible_dialog().expect("a question");
    assert!(
        alert.is::<crate::dialogs::question_dialog::QuestionDialog>(),
        "the confirmation is shown"
    );
    // Keep editing: the editor stays.
    h.press(&["Escape"]);
    assert!(h.dialog().is_some());
    assert!(h.check(0o020).is_active());
    // Discard.
    h.press(&["Escape"]);
    let alert = h
        .window
        .visible_dialog()
        .and_downcast::<crate::dialogs::question_dialog::QuestionDialog>()
        .expect("a question");
    let discard = find_button(alert.upcast_ref(), "Discard").expect("Discard button");
    discard.emit_clicked();
    h.wait("editor closed", &|| h.dialog().is_none());
    assert_eq!(mode_of(&h.left.join("bbb.txt")), 0o644);
}

fn find_button(root: &gtk::Widget, label: &str) -> Option<gtk::Button> {
    if let Some(button) = root.downcast_ref::<gtk::Button>()
        && button.label().as_deref() == Some(label)
    {
        return Some(button.clone());
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        if let Some(found) = find_button(&current, label) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_rename_that_does_not_happen_keeps_permissions_on_the_item_edited() {
    let h = Harness::new("propstaken");
    chmod(&h.left.join("bbb.txt"), 0o644);
    chmod(&h.left.join("ccc.txt"), 0o644);
    h.cursor_on("ccc.txt");
    let dialog = h.open(Page::General);
    let name = h.entry_row("properties-name");
    name.set_text("bbb.txt");
    name.emit_by_name::<()>("apply", &[]);
    Harness::pump(Duration::from_secs(1));
    assert!(h.left.join("ccc.txt").exists());
    assert_eq!(name.text(), "ccc.txt");
    assert_eq!(dialog.title(), "ccc.txt");
    h.show_page("permissions");
    h.check(0o020).activate();
    h.apply();
    h.wait_mode("ccc.txt", 0o664);
    assert_eq!(mode_of(&h.left.join("bbb.txt")), 0o644);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn renaming_from_the_general_page_uses_the_rename_operation() {
    let h = Harness::new("propsrename");
    h.cursor_on("ccc.txt");
    h.open(Page::General);
    let name = h.entry_row("properties-name");
    name.set_text("renamed.txt");
    name.emit_by_name::<()>("apply", &[]);
    let path = h.left.join("renamed.txt");
    h.wait("renamed", &|| path.exists());
    assert!(!h.left.join("ccc.txt").exists());
}

fn screenshot(name: &str) {
    let (Some(dir), Some(display)) = (
        std::env::var_os("LCMD_SHOT_DIR"),
        std::env::var_os("DISPLAY"),
    ) else {
        return;
    };
    Harness::pump(Duration::from_millis(600));
    let status = std::process::Command::new("import")
        .arg("-display")
        .arg(display)
        .args(["-window", "root"])
        .arg(Path::new(&dir).join(name))
        .status()
        .expect("import");
    assert!(status.success(), "screenshot failed");
}

/// With `LCMD_SHOT_DIR` set, saves each page in both colour schemes.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn properties_screenshots() {
    let h = Harness::new("propsshots");
    for (scheme, name) in [
        (adw::ColorScheme::ForceLight, "light"),
        (adw::ColorScheme::ForceDark, "dark"),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        for (item, pages) in [
            ("bbb.txt", &["general", "permissions", "filesystem"][..]),
            ("pic.png", &["general", "details"][..]),
            ("tool", &["details"][..]),
            ("aaa", &["general"][..]),
        ] {
            h.cursor_on(item);
            h.open(Page::General);
            for page in pages {
                h.show_page(page);
                Harness::pump(Duration::from_millis(500));
                screenshot(&format!("properties-{item}-{page}-{name}.png"));
            }
            h.press(&["Escape"]);
            h.wait("editor closed", &|| h.dialog().is_none());
        }
        h.mark(&["bbb.txt", "zzz.txt"]);
        h.open(Page::Permissions);
        Harness::pump(Duration::from_millis(500));
        screenshot(&format!("properties-several-permissions-{name}.png"));
        h.press(&["Escape"]);
        h.wait("editor closed", &|| h.dialog().is_none());
        h.window.dispatch(Msg::ClearMarks);
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn properties_editor_follows_the_size_units_setting() {
    let h = Harness::new("propssizeunits");
    h.cursor_on("tone.wav");
    let bytes = std::fs::metadata(h.left.join("tone.wav")).unwrap().len();
    assert_eq!(bytes, 176_444);
    h.open(Page::General);
    assert_eq!(
        h.row_text("properties-size"),
        format!("172 KiB ({bytes} bytes)")
    );
    h.press(&["Escape"]);
    h.wait("editor closed", &|| h.dialog().is_none());
    h.window
        .save_config_setting("general.size_units", &"fixed_mib")
        .unwrap();
    h.open(Page::General);
    assert_eq!(
        h.row_text("properties-size"),
        format!("0.17 MiB ({bytes} bytes)")
    );
}

/// Group descriptions quote reasons, which may name files and users.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_group_description_shows_markup_characters_as_text() {
    fn labels(widget: &gtk::Widget, found: &mut Vec<String>) {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            found.push(label.text().to_string());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            labels(&current, found);
            child = current.next_sibling();
        }
    }
    libadwaita::init().unwrap();
    let text = "Only \u{201c}a&b <1>\u{201d} may change this";
    let group = crate::properties::group("Ownership", Some(text));
    let mut found = Vec::new();
    labels(group.upcast_ref(), &mut found);
    assert!(found.iter().any(|label| label == text), "{found:?}");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_symbolic_link_shows_what_it_leads_to() {
    let h = Harness::new("propslinks");
    for (target, link) in [
        ("aaa", "dirlink"),
        ("bbb.txt", "filelink"),
        ("filelink", "chain"),
        ("nowhere", "broken"),
    ] {
        std::os::unix::fs::symlink(target, h.left.join(link)).unwrap();
    }
    h.window.dispatch(Msg::Refresh);
    let shown = |name: &str, wanted: &str| {
        h.cursor_on(name);
        h.open(Page::General);
        h.wait(&format!("{wanted} of {name}"), &|| {
            h.texts().iter().any(|text| text == wanted)
        });
        let texts = h.texts();
        screenshot(&format!("properties-{name}-light.png"));
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        screenshot(&format!("properties-{name}-dark.png"));
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::Default);
        h.dialog().unwrap().force_close();
        h.wait("editor closed", &|| h.dialog().is_none());
        assert!(
            !texts.iter().any(|text| text == "application/octet-stream"),
            "{name}: {texts:?}"
        );
        texts
    };
    let texts = shown("dirlink", "Link to a folder");
    assert!(texts.iter().any(|t| t == "inode/directory"), "{texts:?}");
    assert!(!texts.iter().any(|t| t == "Opens with"), "{texts:?}");
    shown("filelink", "text/plain");
    shown("chain", "text/plain");
    let texts = shown("broken", "nowhere (broken)");
    assert!(!texts.iter().any(|t| t == "MIME type"), "{texts:?}");
}
