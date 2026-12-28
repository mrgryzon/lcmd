//! GUI tests of "Add skin…" and "Remove skin…". Ignored: each must run in its
//! own process on an isolated X11 display.
#![allow(clippy::assert_is_empty)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use adw::prelude::*;
use gtk::prelude::*;
use libadwaita as adw;

use super::skins_tests::Harness;
use crate::appearance::skin_add;
use crate::dialogs::question_dialog::QuestionDialog;
use crate::tests::test_input::write_zip;

const TOML: &str = "name = 'Sand'\naccent = '#b5480f'\n[light]\nwindow_bg = '#f4ecd8'\n\
    [images]\nfile_list = 'missing.png'\n";

/// A `.tar.gz` of the files.
fn write_tar_gz(path: &Path, files: &[(&str, &str)]) {
    let mut tar = Vec::new();
    for (name, content) in files {
        let mut header = [0_u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        for (at, value) in [
            (100, "0000755"),
            (108, "0000000"),
            (116, "0000000"),
            (124, format!("{:011o}", content.len()).as_str()),
            (136, "00000000000"),
            (148, "        "),
        ] {
            header[at..at + value.len()].copy_from_slice(value.as_bytes());
        }
        header[156] = b'0';
        header[257..265].copy_from_slice(b"ustar\x0000");
        let sum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        tar.extend_from_slice(&header);
        tar.extend_from_slice(content.as_bytes());
        tar.resize(tar.len().next_multiple_of(512), 0);
    }
    tar.resize(tar.len() + 1024, 0);
    let output = gio::MemoryOutputStream::new_resizable();
    let gzip = gio::ConverterOutputStream::new(
        &output,
        &gio::ZlibCompressor::new(gio::ZlibCompressorFormat::Gzip, -1),
    );
    gzip.write_all(&tar, None::<&gio::Cancellable>).unwrap();
    gzip.close(None::<&gio::Cancellable>).unwrap();
    std::fs::File::create(path)
        .unwrap()
        .write_all(&output.steal_as_bytes())
        .unwrap();
}

fn dialog(harness: &Harness, name: &str) -> QuestionDialog {
    let visible = || {
        harness
            .window
            .visible_dialog()
            .filter(|dialog| dialog.widget_name() == name)
            .and_downcast::<QuestionDialog>()
    };
    harness.wait(name, &|| visible().is_some());
    Harness::pump(Duration::from_millis(300));
    visible().unwrap()
}

fn respond(harness: &Harness, name: &str, response: &str) {
    dialog(harness, name).respond(response);
    Harness::pump(Duration::from_millis(400));
}

/// The text of the labels below `widget`.
fn text(widget: &gtk::Widget) -> String {
    let mut all = widget
        .downcast_ref::<gtk::Label>()
        .map(|label| format!("{}\n", label.text()))
        .unwrap_or_default();
    let mut child = widget.first_child();
    while let Some(current) = child {
        all.push_str(&text(&current));
        child = current.next_sibling();
    }
    all
}

/// "Add skin…" with `source` picked in the chooser, up to the question.
fn add(harness: &Harness, source: &Path) -> QuestionDialog {
    skin_add::TEST_SOURCE.with(|test| *test.borrow_mut() = Some(source.to_owned()));
    WidgetExt::activate_action(&harness.window, "win.add-skin", None).unwrap();
    let kind = if source.is_dir() { "folder" } else { "archive" };
    respond(harness, "skin-add-source", kind);
    dialog(harness, "skin-add-confirm")
}

fn skins(harness: &Harness) -> PathBuf {
    crate::appearance::skins::folder(&harness.window)
}

/// The "Use it now" check of the question.
fn use_now(question: &QuestionDialog) -> gtk::CheckButton {
    find(question.upcast_ref(), &|widget| {
        widget.is::<gtk::CheckButton>()
    })
    .and_downcast()
    .expect("the check")
}

fn chosen(harness: &Harness) -> String {
    harness.window.config_snapshot().appearance.skin
}

fn names(harness: &Harness) -> Vec<String> {
    skin_add::custom(&harness.window)
        .into_iter()
        .map(|(_, name)| name)
        .collect()
}

/// No private folder is left next to the skins folder.
fn assert_clean(harness: &Harness) {
    let config = skins(harness).parent().unwrap().to_owned();
    for entry in std::fs::read_dir(config).unwrap() {
        let name = entry.unwrap().file_name();
        assert!(
            !name.to_string_lossy().starts_with(".skin-add-"),
            "left behind: {name:?}"
        );
    }
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn skins_are_added_from_a_zip_a_tar_gz_and_a_folder() {
    let harness = Harness::new("skin-add", &[], "desktop");
    let zip = harness.directory.join("sand.zip");
    write_zip(&zip, &[("sand/skin.toml", TOML), ("sand/run.sh", "x")]);
    let tar = harness.directory.join("sand.tar.gz");
    write_tar_gz(&tar, &[("skin.toml", TOML), ("LICENSE", "CC0")]);
    let folder = harness.directory.join("dune");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("skin.toml"), TOML).unwrap();
    std::fs::write(folder.join("skin.css"), "button { font-weight: bold; }").unwrap();

    let question = add(&harness, &zip);
    assert_eq!(
        question.heading().as_deref(),
        Some("Add the skin \u{201c}Sand\u{201d}?")
    );
    let shown = text(question.upcast_ref());
    for part in ["Colors for light and dark.", "sand/run.sh", "missing.png"] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    assert!(!question.has_response("replace"));
    assert!(use_now(&question).is_active(), "on at first");
    assert_eq!(use_now(&question).label().as_deref(), Some("Use it now"));
    harness.shot("add-summary");
    crate::dialogs::gui_tests::question_tests::shoot_question(&harness.window, "skin-add");
    question.respond("add");
    harness.wait("the skin in use", &|| chosen(&harness) == "Sand");
    harness.wait("the accent of the skin", &|| {
        harness.color("accent_bg_color") == "#b5480f"
    });

    // The same name again: both are kept.
    let question = add(&harness, &tar);
    assert!(question.has_response("replace") && question.has_response("keep"));
    harness.shot("add-exists");
    use_now(&question).set_active(false);
    question.respond("keep");
    harness.wait("both", &|| names(&harness) == ["Sand", "Sand 2"]);
    Harness::pump(Duration::from_millis(400));
    assert!(harness.window.visible_dialog().is_none(), "one question");
    assert_eq!(chosen(&harness), "Sand");

    // Replacing the one in use shows the new one at once, without a question.
    std::fs::write(folder.join("skin.toml"), TOML.replace("#b5480f", "#107040")).unwrap();
    add(&harness, &folder).respond("replace");
    harness.wait("the accent of the new skin", &|| {
        harness.color("accent_bg_color") == "#107040"
    });
    assert!(harness.window.visible_dialog().is_none());
    assert!(skins(&harness).join("Sand/skin.css").is_file());
    // And it is still watched.
    std::fs::write(
        skins(&harness).join("Sand/skin.toml"),
        TOML.replace("#b5480f", "#402070"),
    )
    .unwrap();
    harness.wait("the saved skin", &|| {
        harness.color("accent_bg_color") == "#402070"
    });
    assert_clean(&harness);
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn cancelling_and_a_refused_archive_add_nothing() {
    let harness = Harness::new("skin-cancel", &[], "desktop");
    let zip = harness.directory.join("sand.zip");
    write_zip(&zip, &[("skin.toml", TOML)]);
    harness.set("appearance.theme", "dark");
    let question = add(&harness, &zip);
    harness.shot("add-summary-dark");
    assert!(use_now(&question).is_active());
    question.respond("cancel");
    Harness::pump(Duration::from_millis(400));
    assert!(names(&harness).is_empty());
    assert_eq!(chosen(&harness), "desktop", "cancelled: nothing is used");
    assert_clean(&harness);

    let bad = harness.directory.join("bad.zip");
    write_zip(&bad, &[("skin.toml", TOML), ("../out.png", "x")]);
    skin_add::read(&harness.window, bad);
    let notice = dialog(&harness, "skin-notice");
    assert!(notice.body().contains("../out.png"), "{}", notice.body());
    harness.shot("add-refused");
    notice.respond("close");
    Harness::pump(Duration::from_millis(400));
    assert!(names(&harness).is_empty());
    assert_clean(&harness);
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn removing_the_skin_in_use_follows_the_desktop_again() {
    let harness = Harness::new(
        "skin-remove",
        &[
            ("mine", "accent = '#b5480f'", ""),
            ("other", "", "button {}"),
        ],
        "mine",
    );
    harness
        .window
        .save_config_setting("general.use_trash", &false)
        .unwrap();
    WidgetExt::activate_action(&harness.window, "win.remove-skin", None).unwrap();
    let question = dialog(&harness, "skin-remove");
    assert!(question.body().contains("cannot be undone"));
    harness.shot("remove");
    question.respond("cancel");
    Harness::pump(Duration::from_millis(400));
    assert!(skins(&harness).join("mine").is_dir());

    WidgetExt::activate_action(&harness.window, "win.remove-skin", None).unwrap();
    respond(&harness, "skin-remove", "remove");
    harness.wait("the folder gone", &|| {
        !skins(&harness).join("mine").exists()
    });
    harness.wait("follow desktop", &|| chosen(&harness) == "desktop");
    assert_eq!(names(&harness), ["other"]);
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn preferences_list_what_is_added_and_removed() {
    let harness = Harness::new("skin-prefs", &[], "desktop");
    let zip = harness.directory.join("sand.zip");
    write_zip(&zip, &[("skin.toml", TOML)]);
    let (close, page) = crate::settings::test_open_page(&harness.window, "appearance");
    Harness::pump(Duration::from_millis(500));
    let root: gtk::Widget = harness.window.clone().upcast();
    let remove_row = || {
        find(&root, &|widget| {
            widget
                .downcast_ref::<adw::ActionRow>()
                .is_some_and(|row| row.title() == "Remove one of your skins")
        })
        .or_else(|| {
            find(&page, &|widget| {
                widget
                    .downcast_ref::<adw::ActionRow>()
                    .is_some_and(|row| row.title() == "Remove one of your skins")
            })
        })
        .unwrap()
    };
    let combo = find(&page, &|widget| {
        widget
            .downcast_ref::<adw::ComboRow>()
            .is_some_and(|row| row.title() == "Skin")
    })
    .and_downcast::<adw::ComboRow>()
    .unwrap();
    let selected = || {
        combo
            .selected_item()
            .and_downcast::<gtk::StringObject>()
            .map(|item| item.string().to_string())
            .unwrap_or_default()
    };
    assert!(!remove_row().is_sensitive());
    let button = find(&page, &|widget| widget.widget_name() == "skin-add")
        .and_downcast::<gtk::Button>()
        .unwrap();
    skin_add::TEST_SOURCE.with(|test| *test.borrow_mut() = Some(zip.clone()));
    button.emit_clicked();
    respond(&harness, "skin-add-source", "archive");
    respond(&harness, "skin-add-confirm", "add");
    harness.wait("the skin chosen", &|| selected() == "Sand");
    assert_eq!(chosen(&harness), "Sand");
    assert!(remove_row().is_sensitive());
    combo.grab_focus();
    harness.shot("preferences");

    // Into the trash, as `general.use_trash` says by default.
    find(&page, &|widget| {
        widget.widget_name() == "skin-remove-button"
    })
    .and_downcast::<gtk::Button>()
    .unwrap()
    .emit_clicked();
    respond(&harness, "skin-remove", "remove");
    harness.wait("follow desktop", &|| selected() == "Follow desktop");
    assert!(!remove_row().is_sensitive());
    close();
}

/// Starts reading `source` with the worker held, and waits for the question
/// that says so.
fn read_held(harness: &Harness, source: &Path) -> (mpsc::Sender<()>, QuestionDialog) {
    let (release, hold) = mpsc::channel();
    skin_add::TEST_HOLD.with(|test| *test.borrow_mut() = Some(hold));
    skin_add::read(&harness.window, source.to_owned());
    let waiting = dialog(harness, "skin-add-reading");
    (release, waiting)
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn a_slow_reading_says_so_and_can_be_cancelled() {
    let harness = Harness::new("skin-slow", &[], "desktop");
    let zip = harness.directory.join("sand.zip");
    write_zip(&zip, &[("skin.toml", TOML)]);
    let reads = || skin_add::TEST_READS.with(std::cell::Cell::get);

    let (release, _) = read_held(&harness, &zip);
    harness.shot("add-reading");
    release.send(()).unwrap();
    // Closing that question is not its Cancel.
    let question = dialog(&harness, "skin-add-confirm");
    question.respond("cancel");
    Harness::pump(Duration::from_millis(400));

    let (release, waiting) = read_held(&harness, &zip);
    waiting.respond("cancel");
    Harness::pump(Duration::from_millis(400));
    release.send(()).unwrap();
    harness.wait("the cancelled reading", &|| reads() == 2);
    Harness::pump(Duration::from_millis(400));
    assert!(harness.window.visible_dialog().is_none());
    assert!(names(&harness).is_empty());
    assert_clean(&harness);
}

#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn no_end_of_adding_is_silent() {
    let harness = Harness::new("skin-ends", &[], "desktop");
    skin_add::picked(
        &harness.window,
        Ok(lcmd_gio::file_for_uri("nowhere:///sand.zip")),
    );
    let notice = dialog(&harness, "skin-notice");
    assert!(notice.body().contains("no path"), "{}", notice.body());
    notice.respond("close");
    Harness::pump(Duration::from_millis(400));

    // A worker that panics.
    let (release, _) = read_held(&harness, &harness.directory.clone());
    drop(release);
    let notice = dialog(&harness, "skin-notice");
    assert!(notice.body().contains("unexpectedly"), "{}", notice.body());
    notice.respond("close");
}

fn find(widget: &gtk::Widget, wanted: &dyn Fn(&gtk::Widget) -> bool) -> Option<gtk::Widget> {
    if wanted(widget) {
        return Some(widget.clone());
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        if let Some(found) = find(&current, wanted) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

/// The question about a skin, with its check, audited.
#[test]
#[ignore = "GUI test: run in its own process (tools/test-in-container.sh --ignored)"]
fn a11y_audit_the_add_skin_question() {
    let harness = Harness::new("skin-a11y", &[], "desktop");
    let zip = harness.directory.join("sand.zip");
    write_zip(&zip, &[("skin.toml", TOML)]);
    let question = add(&harness, &zip);
    crate::dialogs::gui_tests::question_tests::assert_accessible(question.upcast_ref());
}
