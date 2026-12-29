//! GUI tests of file comments: the "Edit comment…" command, the Comment
//! column, the status line and what lands on disk. Ignored: each must run in
//! its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location, Msg, Side};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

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

fn wait(what: &str, condition: &dyn Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        pump(Duration::from_millis(20));
    }
}

fn find(root: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    if root.widget_name() == name {
        return Some(root.clone());
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        if let Some(found) = find(&current, name) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

struct Harness {
    window: LcmdWindow,
    left: PathBuf,
    root: PathBuf,
    _app: libadwaita::Application,
}

impl Harness {
    /// A window on `left` (made by `prepare`) with the Comment column shown;
    /// `settings` are extra `section.key = value` config values.
    fn new(id: &str, prepare: &dyn Fn(&Path), settings: &[(&str, &str)]) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let root = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let left = root.join("left");
        let right = root.join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        prepare(&left);
        let mut store = ConfigStore::open(Some(&root.join("config"))).unwrap();
        for (key, value) in settings {
            match *value {
                "true" | "false" => store.set(key, *value == "true").unwrap(),
                _ => store.set(key, (*value).to_owned()).unwrap(),
            }
        }
        let mut modes = store.config().view_modes.clone();
        for column in &mut modes[0].columns {
            if column.id == lcmd_core::comments::COLUMN_ID {
                column.visible = true;
            }
        }
        store.set("view_modes", &modes).unwrap();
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
        window.set_view_modes(modes);
        window.set_default_size(1100, 600);
        window.present();
        // Hidden files are shown by default; the comment file must be hidden
        // from a listing that hides them.
        window.dispatch(Msg::SwitchActiveTo(Side::Left));
        window.dispatch(Msg::ToggleHidden);
        Self {
            window,
            left,
            root,
            _app: app,
        }
    }

    fn rows(&self) -> Vec<crate::panel::EntryObject> {
        let model = self.window.panel(Side::Left).selection().model().unwrap();
        (0..model.n_items())
            .filter_map(|index| {
                model
                    .item(index)
                    .and_downcast::<crate::panel::EntryObject>()
            })
            .collect()
    }

    /// The Comment cell of the row `name`.
    fn comment(&self, name: &str) -> String {
        self.rows()
            .into_iter()
            .find(|object| object.name() == name)
            .unwrap_or_else(|| panic!("no row {name}"))
            .comment()
    }

    fn tip(&self, name: &str) -> String {
        self.rows()
            .into_iter()
            .find(|object| object.name() == name)
            .unwrap()
            .comment_tip()
    }

    fn names(&self) -> Vec<String> {
        self.window
            .panel(Side::Left)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    }

    fn cursor_on(&self, name: &str) {
        let selection = self.window.panel(Side::Left).selection();
        let index = self
            .rows()
            .iter()
            .position(|object| object.name() == name)
            .unwrap_or_else(|| panic!("no row {name}"));
        selection.set_selected(u32::try_from(index).unwrap());
        wait("the cursor", &|| {
            self.window
                .panel(Side::Left)
                .selected_entry()
                .is_some_and(|entry| entry.name == name)
        });
        pump(Duration::from_millis(50));
    }

    fn status(&self) -> String {
        self.window.panel(Side::Left).status_text().to_string()
    }

    /// Opens the dialog for the cursor item with the command, types `text` and
    /// saves.
    fn edit(&self, text: &str) {
        self.window.edit_comment();
        let dialog = adw::prelude::AdwApplicationWindowExt::visible_dialog(&self.window)
            .expect("the comment dialog is open");
        let content = adw::prelude::AdwDialogExt::child(&dialog).unwrap();
        let view = find(&content, "comment-text")
            .and_downcast::<gtk::TextView>()
            .unwrap();
        view.buffer().set_text(text);
        find(&content, "comment-save")
            .and_downcast::<gtk::Button>()
            .unwrap()
            .emit_clicked();
        pump(Duration::from_millis(100));
    }

    fn file(&self) -> PathBuf {
        self.left.join("descript.ion")
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn skip_without_display() -> bool {
    std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none()
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_command_writes_descript_ion_and_the_panel_shows_the_comment() {
    if skip_without_display() {
        return;
    }
    let harness = Harness::new(
        "commentsedit",
        &|dir| {
            for name in ["a.txt", "b.txt", "my file.txt"] {
                std::fs::write(dir.join(name), "x").unwrap();
            }
        },
        &[],
    );
    wait("the listing", &|| harness.names().len() == 3);
    assert!(
        !harness.file().exists(),
        "nothing is written before a comment is"
    );

    // A comment with two lines for a name with a space.
    harness.cursor_on("my file.txt");
    harness.edit("First line\nSecond \\ line");
    wait("descript.ion", &|| harness.file().exists());
    let mut expected = vec![0xEF, 0xBB, 0xBF];
    expected.extend_from_slice(b"\"my file.txt\" First line\\nSecond \\\\ line");
    expected.extend_from_slice(&[0x04, 0xC2]);
    expected.extend_from_slice(b"\r\n");
    assert_eq!(std::fs::read(harness.file()).unwrap(), expected);
    wait("the Comment column", &|| {
        harness.comment("my file.txt") == "First line ⏎ Second \\ line"
    });
    assert_eq!(harness.tip("my file.txt"), "First line\nSecond \\ line");
    wait("the status line", &|| {
        harness.status().contains("First line ⏎ Second \\ line")
    });
    assert_eq!(harness.comment("a.txt"), "");
    // The comment file is hidden from the listing like a dot file.
    wait("the hidden listing", &|| {
        !harness.names().contains(&"descript.ion".to_owned())
    });
    // Moving the cursor off the item removes it from the status line.
    harness.cursor_on("a.txt");
    wait("the status line", &|| {
        !harness.status().contains("First line")
    });

    // A second comment is appended after the first; the first stays.
    harness.edit("Plain");
    wait("two entries", &|| {
        std::fs::read(harness.file())
            .is_ok_and(|bytes| bytes.windows(7).any(|window| window == b"a.txt P"))
    });
    let text = std::fs::read(harness.file()).unwrap();
    assert!(text.starts_with(&expected[..3]));
    assert_eq!(text.windows(2).filter(|pair| *pair == b"\r\n").count(), 2);
    wait("the column", &|| harness.comment("a.txt") == "Plain");
    assert_eq!(
        harness.comment("my file.txt"),
        "First line ⏎ Second \\ line"
    );

    // Several items share one comment.
    gio::prelude::ActionGroupExt::activate_action(&harness.window, "mark-all", None);
    pump(Duration::from_millis(100));
    harness.edit("Shared");
    wait("shared comments", &|| {
        ["a.txt", "b.txt", "my file.txt"]
            .iter()
            .all(|name| harness.comment(name) == "Shared")
    });
    gio::prelude::ActionGroupExt::activate_action(&harness.window, "clear-marks", None);

    // An empty text clears; the file goes with the last comment.
    for name in ["a.txt", "b.txt", "my file.txt"] {
        harness.cursor_on(name);
        harness.edit("");
        wait("the comment to go", &|| harness.comment(name).is_empty());
    }
    wait("descript.ion to go", &|| !harness.file().exists());
    wait("the cleared column", &|| {
        harness.comment("a.txt").is_empty() && harness.comment("my file.txt").is_empty()
    });
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_total_commander_file_with_cp1250_and_several_lines_is_shown() {
    if skip_without_display() {
        return;
    }
    let harness = Harness::new(
        "commentstc",
        &|dir| {
            for name in ["readme.txt", "Zażółć.txt", "plain.txt"] {
                std::fs::write(dir.join(name), "x").unwrap();
            }
            // Written by Total Commander on a Polish Windows: DOS-style upper
            // case file name, an 8-bit (CP1250) comment, and a comment of two
            // lines with the marker bytes.
            let mut bytes = Vec::new();
            bytes.extend_from_slice(b"README.TXT Za\xbf\xf3\xb3\xe6 g\xea\x9cl\xb9 ja\x9f\xf1\r\n");
            bytes.extend_from_slice(b"\"Za\xbf\xf3\xb3\xe6.txt\" first\\nsecond");
            bytes.extend_from_slice(&[0x04, 0xC2]);
            bytes.extend_from_slice(b"\r\n; foreign line\r\n");
            std::fs::write(dir.join("DESCRIPT.ION"), bytes).unwrap();
        },
        &[("comments.legacy_encoding", "cp1250")],
    );
    wait("the comments", &|| {
        harness
            .rows()
            .iter()
            .any(|object| object.name() == "readme.txt" && !object.comment().is_empty())
    });
    assert_eq!(harness.comment("readme.txt"), "Zażółć gęślą jaźń");
    assert_eq!(harness.comment("Zażółć.txt"), "first ⏎ second");
    assert_eq!(harness.comment("plain.txt"), "");
    assert!(
        !harness
            .names()
            .iter()
            .any(|name| name.eq_ignore_ascii_case("descript.ion")),
        "hidden from the listing: {:?}",
        harness.names()
    );

    // Changing one comment keeps the foreign line and the other entries, and
    // writes UTF-8 with a mark.
    harness.cursor_on("plain.txt");
    harness.edit("New");
    wait("the rewrite", &|| {
        std::fs::read(harness.left.join("DESCRIPT.ION"))
            .is_ok_and(|bytes| bytes.starts_with(&[0xEF, 0xBB, 0xBF]))
    });
    // The mark (0x04 0xC2) is not valid UTF-8 by design: read it lossily.
    let text = String::from_utf8_lossy(&std::fs::read(harness.left.join("DESCRIPT.ION")).unwrap())
        .replace(['\u{4}', '\u{FFFD}'], "");
    assert!(
        text.contains("README.TXT Zażółć gęślą jaźń\r\n"),
        "{text:?}"
    );
    assert!(text.contains("; foreign line\r\n"), "{text:?}");
    assert!(text.contains("plain.txt New\r\n"), "{text:?}");
    assert!(
        !harness.left.join("descript.ion").exists() || cfg!(windows),
        "the existing upper-case file is kept"
    );
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn extended_attributes_keep_comments_when_chosen() {
    if skip_without_display() {
        return;
    }
    let probe = std::env::temp_dir().join(format!("lcmd-xattr-probe-{}", std::process::id()));
    std::fs::write(&probe, "x").unwrap();
    let works = lcmd_core::comments::xattr::write(&probe, Some("probe")).is_ok();
    let _ = std::fs::remove_file(&probe);
    if !works {
        eprintln!("skipped: no user extended attributes in the temporary folder");
        return;
    }
    let harness = Harness::new(
        "commentsxattr",
        &|dir| {
            std::fs::write(dir.join("a.txt"), "x").unwrap();
            std::fs::write(dir.join("b.txt"), "x").unwrap();
            lcmd_core::comments::xattr::write(&dir.join("b.txt"), Some("from before")).unwrap();
        },
        &[("comments.storage", "xattr")],
    );
    wait("the listing", &|| harness.names().len() == 2);
    wait("the comment of b.txt", &|| {
        harness.comment("b.txt") == "from before"
    });
    harness.cursor_on("a.txt");
    harness.edit("In an attribute");
    wait("the attribute", &|| {
        lcmd_core::comments::xattr::read(&harness.left.join("a.txt"))
            .ok()
            .flatten()
            .as_deref()
            == Some("In an attribute")
    });
    wait("the column", &|| {
        harness.comment("a.txt") == "In an attribute"
    });
    assert!(!harness.file().exists(), "no descript.ion is written");
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_command_is_refused_where_comments_cannot_be_kept() {
    if skip_without_display() {
        return;
    }
    let harness = Harness::new(
        "commentsrefuse",
        &|dir| std::fs::write(dir.join("a.txt"), "x").unwrap(),
        &[],
    );
    wait("the listing", &|| harness.names().len() == 1);
    assert!(harness.window.comment_denial().is_none());
    // A view of search results is not a folder.
    harness.window.dispatch(Msg::Navigate(Location::Virtual {
        id: "search".into(),
    }));
    pump(Duration::from_millis(200));
    let denial = harness.window.comment_denial().expect("refused");
    assert_ne!(denial.reason, "");
    let action = harness
        .window
        .lookup_action("edit-comment")
        .and_downcast::<gio::SimpleAction>()
        .unwrap();
    assert!(!action.is_enabled());
}

/// With `LCMD_SHOT_DIR` set, saves the Comment column and the dialog in both
/// colour schemes (nothing is saved otherwise).
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn comment_screenshots() {
    let Some(dir) = std::env::var_os("LCMD_SHOT_DIR") else {
        return;
    };
    let harness = Harness::new(
        "commentshots",
        &|folder| {
            for name in [
                "budget-2026.ods",
                "contacts.csv",
                "notes draft.txt",
                "photo.jpg",
            ] {
                std::fs::write(folder.join(name), "x").unwrap();
            }
            let mut bytes = vec![0xEF, 0xBB, 0xBF];
            bytes.extend_from_slice(b"budget-2026.ods Quarterly figures, checked with finance\r\n");
            bytes.extend_from_slice(
                b"\"notes draft.txt\" Draft: still to be reviewed\\nby the whole team",
            );
            bytes.extend_from_slice(&[0x04, 0xC2]);
            bytes.extend_from_slice(b"\r\ncontacts.csv Sent to the client on Friday\r\n");
            std::fs::write(folder.join("descript.ion"), bytes).unwrap();
        },
        &[],
    );
    wait("the listing", &|| harness.names().len() == 4);
    wait("the comments", &|| {
        harness.comment("notes draft.txt") == "Draft: still to be reviewed ⏎ by the whole team"
    });
    harness.cursor_on("notes draft.txt");
    harness.window.set_default_size(1100, 420);
    for (scheme, suffix) in [
        (libadwaita::ColorScheme::ForceLight, "light"),
        (libadwaita::ColorScheme::ForceDark, "dark"),
    ] {
        libadwaita::StyleManager::default().set_color_scheme(scheme);
        pump(Duration::from_millis(600));
        crate::devtools::window_texture(&harness.window)
            .expect("window texture")
            .save_to_png(Path::new(&dir).join(format!("comment-column-{suffix}.png")))
            .expect("PNG");
    }
    harness.window.set_default_size(900, 420);
    for (scheme, suffix) in [
        (libadwaita::ColorScheme::ForceLight, "light"),
        (libadwaita::ColorScheme::ForceDark, "dark"),
    ] {
        libadwaita::StyleManager::default().set_color_scheme(scheme);
        pump(Duration::from_millis(600));
        crate::devtools::window_texture(&harness.window)
            .expect("window texture")
            .save_to_png(Path::new(&dir).join(format!("comment-column-narrow-{suffix}.png")))
            .expect("PNG");
    }
    harness.window.set_default_size(1100, 420);
    harness.window.edit_comment();
    for (scheme, suffix) in [
        (libadwaita::ColorScheme::ForceLight, "light"),
        (libadwaita::ColorScheme::ForceDark, "dark"),
    ] {
        libadwaita::StyleManager::default().set_color_scheme(scheme);
        pump(Duration::from_millis(600));
        crate::devtools::window_texture(&harness.window)
            .expect("window texture")
            .save_to_png(Path::new(&dir).join(format!("comment-dialog-{suffix}.png")))
            .expect("PNG");
    }
}

/// The comment file of `dir` as (name, comment) lines.
fn entries(dir: &Path) -> Vec<(String, String)> {
    let Ok(bytes) = std::fs::read(dir.join("descript.ion")) else {
        return Vec::new();
    };
    lcmd_core::comments::DescriptIon::parse(&bytes, lcmd_core::code_page::CodePage::Cp1252)
        .comments()
        .into_iter()
        .map(|(name, comment)| (name.to_owned(), comment.to_owned()))
        .collect()
}

fn entry(name: &str, comment: &str) -> (String, String) {
    (name.to_owned(), comment.to_owned())
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn copy_move_and_delete_carry_the_comments_along() {
    if skip_without_display() {
        return;
    }
    let harness = Harness::new(
        "commentssync",
        &|dir| {
            for name in ["a.txt", "b.txt", "c.txt"] {
                std::fs::write(dir.join(name), "x").unwrap();
            }
            std::fs::write(
                dir.join("descript.ion"),
                "a.txt about a\r\nb.txt about b\r\nc.txt about c\r\n",
            )
            .unwrap();
        },
        &[],
    );
    let right = harness.root.join("right");
    wait("the listing", &|| harness.names().len() == 3);
    let ops = harness.window.operations();
    let activate = |action: &str| {
        gio::prelude::ActionGroupExt::activate_action(&harness.window, action, None);
    };

    // F5: the comment appears at the target, stays at the source.
    harness.cursor_on("a.txt");
    activate("copy");
    wait("the copy dialog", &|| ops.test_has_form());
    ops.test_submit_copy();
    wait("the copy", &|| right.join("a.txt").exists());
    wait("the comment at the target", &|| {
        entries(&right) == vec![entry("a.txt", "about a")]
    });
    assert_eq!(entries(&harness.left).len(), 3, "the source keeps it");

    // F6: the comment leaves the source and arrives at the target.
    harness.cursor_on("b.txt");
    activate("move");
    wait("the move dialog", &|| ops.test_has_form());
    ops.test_submit_move();
    wait("the move", &|| right.join("b.txt").exists());
    wait("the comment moved", &|| {
        entries(&right) == vec![entry("a.txt", "about a"), entry("b.txt", "about b")]
            && entries(&harness.left) == vec![entry("a.txt", "about a"), entry("c.txt", "about c")]
    });

    // F8: the entry goes; the file goes with the last entry.
    for (name, left) in [
        ("c.txt", vec![entry("a.txt", "about a")]),
        ("a.txt", Vec::new()),
    ] {
        harness.cursor_on(name);
        activate("delete-permanent");
        wait("the delete dialog", &|| ops.test_has_alert());
        ops.test_confirm_delete();
        wait("the deletion", &|| !harness.left.join(name).exists());
        wait("the entry to go", &|| entries(&harness.left) == left);
    }
    wait("descript.ion to go", &|| !harness.file().exists());
    assert_eq!(entries(&right).len(), 2, "the copies keep theirs");
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn with_keep_in_sync_off_a_copy_leaves_the_comment_behind() {
    if skip_without_display() {
        return;
    }
    let harness = Harness::new(
        "commentsnosync",
        &|dir| {
            std::fs::write(dir.join("a.txt"), "x").unwrap();
            std::fs::write(dir.join("descript.ion"), "a.txt about a\r\n").unwrap();
        },
        &[("comments.keep_in_sync", "false")],
    );
    let right = harness.root.join("right");
    wait("the listing", &|| harness.names().len() == 1);
    harness.cursor_on("a.txt");
    gio::prelude::ActionGroupExt::activate_action(&harness.window, "copy", None);
    let ops = harness.window.operations();
    wait("the copy dialog", &|| ops.test_has_form());
    ops.test_submit_copy();
    wait("the copy", &|| right.join("a.txt").exists());
    pump(Duration::from_millis(300));
    assert!(!right.join("descript.ion").exists());
}

/// The width of the label that shows `text`, if some label does.
fn label_width(root: &gtk::Widget, text: &str) -> Option<i32> {
    if let Some(label) = root.downcast_ref::<gtk::Label>()
        && label.text() == text
        && label.is_mapped()
    {
        return Some(label.width());
    }
    let mut child = root.first_child();
    while let Some(current) = child {
        if let Some(found) = label_width(&current, text) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_comment_column_makes_way_for_the_name_column_in_a_narrow_panel() {
    if skip_without_display() {
        return;
    }
    let harness = Harness::new(
        "commentsnarrow",
        &|dir| {
            std::fs::write(dir.join("quarterly-budget.ods"), "x").unwrap();
            std::fs::write(
                dir.join("descript.ion"),
                "quarterly-budget.ods Quarterly figures, checked with finance\r\n",
            )
            .unwrap();
        },
        &[],
    );
    harness.window.set_default_size(900, 420);
    wait("the listing", &|| harness.names().len() == 1);
    wait("the comment", &|| {
        harness
            .comment("quarterly-budget.ods")
            .starts_with("Quarterly")
    });
    let root: gtk::Widget = harness.window.clone().upcast();
    wait("the layout", &|| {
        label_width(&root, "quarterly-budget.ods").is_some()
    });
    pump(Duration::from_millis(300));
    let name = label_width(&root, "quarterly-budget.ods").unwrap();
    // Five columns do not fit a 440 px panel: Name stays readable (it was
    // squeezed to one letter, 20 px) and the Comment column gives way. The width
    // of ten characters depends on the platform's font.
    let ten = root.create_pango_layout(Some("quarterly…")).pixel_size().0;
    assert!(ten > 40, "{ten}");
    assert!(name >= ten, "the Name label is {name} px wide, not {ten}");
    let text = "Quarterly figures, checked with finance";
    assert_eq!(label_width(&root, text), None);

    // With room it is back, with a width that shows something.
    harness.window.set_default_size(1400, 420);
    wait("the Comment column", &|| {
        label_width(&root, text).is_some_and(|width| width >= 40)
    });
    let name = label_width(&root, "quarterly-budget.ods").unwrap();
    assert!(name >= ten, "the Name label is {name} px wide, not {ten}");
}
