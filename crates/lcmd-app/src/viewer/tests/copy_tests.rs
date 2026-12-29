//! Ctrl+A and Ctrl+C in the viewer: the whole document, in every view.

use super::*;
use crate::tests::patience::PATIENCE;

/// Longer than a line is read as, so its row is cut.
fn long_line() -> String {
    format!("{}end", "word ".repeat(20_000))
}

/// The file of [`lines`] as it is copied.
fn lines() -> String {
    let mut text = String::from("first\n\n");
    text.push_str(&long_line());
    text.push('\n');
    for number in 0..1500 {
        use std::fmt::Write as _;
        let _ = writeln!(text, "row {number}");
    }
    text
}

fn setup(work: &std::path::Path, _: &mut ConfigStore) {
    std::fs::write(work.join("lines.txt"), lines().replace('\n', "\r\n")).unwrap();
    std::fs::write(work.join("data.json"), "{\"a\":[1,2]}").unwrap();
    std::fs::write(work.join("cp.txt"), b"za\xBF\xF3\xB3\xE6 g\xEA\xB6l\xB9\n").unwrap();
    std::fs::write(work.join("app.log"), "\x1b[31merror\x1b[0m one\ntwo\n").unwrap();
    std::fs::write(
        work.join("doc.md"),
        "# Title\n\nSome *text*.\n\n- one\n- two\n\n| a | b |\n|---|---|\n| 1 | 2 |\n",
    )
    .unwrap();
    std::fs::write(work.join("small.bin"), [0_u8, 1, b'A', 0xff]).unwrap();
    let huge = std::fs::File::create(work.join("huge.txt")).unwrap();
    huge.set_len(65 * 1024 * 1024).unwrap();
    std::fs::write(work.join("large.txt"), "0123456789abcde\n".repeat(1 << 20)).unwrap();
}

pub(super) const SENTINEL: &str = "not copied";

pub(super) fn read_clipboard(h: &Harness) -> String {
    let found: Rc<RefCell<Option<Option<String>>>> = Rc::default();
    let slot = found.clone();
    h.window
        .clipboard()
        .read_text_async(gtk::gio::Cancellable::NONE, move |result| {
            slot.replace(Some(result.ok().flatten().map(Into::into)));
        });
    h.wait("the clipboard", &|| found.borrow().is_some());
    found.take().flatten().unwrap_or_default()
}

pub(super) fn sentinel(h: &Harness) {
    h.window.clipboard().set_text(SENTINEL);
}

/// Waits until the clipboard holds something else than the sentinel.
pub(super) fn copied(h: &Harness) -> String {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let text = read_clipboard(h);
        if text != SENTINEL {
            return text;
        }
        assert!(Instant::now() < deadline, "nothing was copied");
        Harness::pump(Duration::from_millis(50));
    }
}

fn select_and_copy(h: &Harness) -> String {
    sentinel(h);
    h.press(&["Control_L+a"]);
    h.press(&["Control_L+c"]);
    copied(h)
}

pub(super) fn root(h: &Harness) -> gtk::Widget {
    h.viewer_window()
        .expect("viewer open")
        .child()
        .expect("child")
}

pub(super) fn stack(root: &gtk::Widget) -> gtk::Stack {
    descendants(root)
        .into_iter()
        .find_map(|widget| widget.downcast::<gtk::Stack>().ok())
        .expect("the content")
}

/// Whether the selection is drawn: the colour of it shows on screen.
fn selected(h: &Harness) -> bool {
    h.viewer_window().is_some() && drawn(&root(h))
}

pub(super) fn drawn(root: &gtk::Widget) -> bool {
    find_named(root, "viewer-selection").is_some_and(|area| area.has_css_class("has-selection"))
}

fn status(h: &Harness) -> String {
    h.viewer_widget("viewer-status")
        .downcast::<gtk::Label>()
        .unwrap()
        .text()
        .to_string()
}

fn close(h: &Harness) {
    h.press(&["Escape"]);
    h.assert_closed("viewer closed");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn copy_takes_the_whole_text_whatever_is_loaded() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("copytext", ViewerOpenIn::SeparateWindow, &setup);
    h.open("lines.txt");
    // Nothing selected: nothing copied.
    sentinel(&h);
    h.press(&["Control_L+c"]);
    assert_eq!(read_clipboard(&h), SENTINEL);
    assert_eq!(select_and_copy(&h), lines());
    assert!(selected(&h));
    screenshot("copy-selected-light");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("copy-selected-dark");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
    // Rows loaded later, and wrapped ones.
    h.press(&["Control_L+End"]);
    h.wait("the end", &|| h.text_window().1 >= 1500);
    assert!(selected(&h));
    h.press(&["w"]);
    assert!(selected(&h));
    sentinel(&h);
    h.press(&["Control_L+Insert"]);
    assert_eq!(copied(&h), lines());
    // A mode change clears it.
    h.press(&["2"]);
    assert!(!selected(&h));
    h.press(&["1"]);
    sentinel(&h);
    h.press(&["Control_L+c"]);
    assert_eq!(read_clipboard(&h), SENTINEL);
    // In the search field the keys act on the field.
    h.press(&["Control_L+f"]);
    h.search_entry().set_text("needle");
    assert_eq!(select_and_copy(&h), "needle");
    assert!(!selected(&h));
    h.press(&["Escape", "Escape"]);
    // Escape still closes at once with a selection.
    h.press(&["Control_L+a"]);
    close(&h);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn copy_gives_what_each_view_shows() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("copyviews", ViewerOpenIn::SeparateWindow, &setup);
    h.open("data.json");
    h.wait("formatting offered", &|| {
        h.viewer_widget("viewer-mode-formatted").is_visible()
    });
    let formatted = h
        .viewer_widget("viewer-mode-formatted")
        .downcast::<gtk::ToggleButton>()
        .unwrap();
    h.press(&["1"]);
    assert_eq!(select_and_copy(&h), "{\"a\":[1,2]}");
    formatted.emit_clicked();
    h.wait("formatted", &|| status(&h).contains("formatted"));
    Harness::pump(Duration::from_millis(300));
    assert_eq!(
        select_and_copy(&h),
        "{\n  \"a\": [\n    1,\n    2\n  ]\n}\n"
    );
    close(&h);

    h.open("cp.txt");
    h.press(&["1"]);
    let encoded = select_and_copy(&h);
    assert_eq!(encoded.chars().count(), 13, "decoded as shown: {encoded}");
    assert!(!encoded.contains('\u{fffd}'));
    close(&h);

    h.open("app.log");
    h.press(&["1"]);
    assert_eq!(select_and_copy(&h), "error one\ntwo\n");
    close(&h);

    h.open("doc.md");
    h.press(&["3"]);
    h.wait("the document", &|| {
        descendants(&root(&h))
            .iter()
            .any(|widget| widget.widget_name() == "document-block-0" && widget.is_mapped())
    });
    assert_eq!(
        select_and_copy(&h),
        "Title\n\nSome text.\n\n• one\n• two\n\na\tb\n1\t2\n"
    );
    screenshot("copy-selected-document");
    h.press(&["1"]);
    assert!(select_and_copy(&h).starts_with("# Title\n\nSome *text*."));
    h.press(&["4"]);
    h.wait("metadata", &|| {
        find_named(&root(&h), "metadata-file-name").is_some()
    });
    let metadata = select_and_copy(&h);
    assert!(metadata.starts_with("File\nName\tdoc.md\n"), "{metadata}");
    screenshot("copy-selected-metadata");
    close(&h);

    h.open("small.bin");
    h.press(&["2"]);
    let hex = select_and_copy(&h);
    assert!(hex.starts_with("0000000000000000  00 01 41 FF "), "{hex}");
    assert!(hex.ends_with(" ..A.\n"), "{hex}");
    close(&h);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn copy_of_a_big_file_is_complete_or_refused() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("copybig", ViewerOpenIn::SeparateWindow, &setup);
    h.open("large.txt");
    h.press(&["1"]);
    let text = select_and_copy(&h);
    assert_eq!(text.len(), 16 << 20);
    close(&h);
    h.open("huge.txt");
    h.press(&["1"]);
    sentinel(&h);
    h.press(&["Control_L+a"]);
    h.press(&["Control_L+c"]);
    h.wait("the reason", &|| status(&h).contains("nothing copied"));
    assert_eq!(read_clipboard(&h), SENTINEL);
    h.press(&["2"]);
    h.press(&["Control_L+a"]);
    h.press(&["Control_L+c"]);
    h.wait("the reason in hex", &|| status(&h).contains("16"));
    assert_eq!(read_clipboard(&h), SENTINEL);
    close(&h);
}

/// A left click in the middle of the content of the inline viewer.
fn click_content(h: &Harness, button: &str) {
    let content = stack(&root(h));
    let bounds = content.compute_bounds(&h.window).unwrap();
    let (dx, dy) = crate::tests::test_input::surface_offset(&h.window);
    let mut command = crate::tests::test_input::command(button);
    command
        .arg((f64::from(bounds.x() + bounds.width() / 2.0) + dx).to_string())
        .arg((f64::from(bounds.y() + bounds.height() / 2.0) + dy).to_string());
    assert!(command.status().expect("python3").success(), "click failed");
    Harness::pump(Duration::from_millis(300));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn copy_menu_and_clicks_in_the_inline_viewer() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("copymenu", ViewerOpenIn::WindowOverlay, &setup);
    h.select("app.log");
    h.press(&["F3"]);
    h.wait("viewer open", &|| {
        crate::viewer::viewer_integration::inline_viewer_active(&h.window)
    });
    Harness::pump(Duration::from_millis(600));
    // Not the files of the panel either.
    sentinel(&h);
    h.press(&["Control_L+c"]);
    assert_eq!(read_clipboard(&h), SENTINEL);
    assert_eq!(select_and_copy(&h), "error one\ntwo\n");
    click_content(&h, "send_click");
    assert!(!selected(&h), "a click clears the selection");
    // The menu of the keyboard.
    h.press(&["Shift_L+F10"]);
    let menu = || {
        descendants(&root(&h))
            .into_iter()
            .find_map(|widget| widget.downcast::<gtk::PopoverMenu>().ok())
            .filter(WidgetExt::is_visible)
    };
    h.wait("the menu", &|| menu().is_some());
    screenshot("copy-context-menu");
    let open = menu().unwrap();
    open.activate_action("viewer-text.select-all", None)
        .unwrap();
    assert!(selected(&h));
    // Opened again, with something selected, it copies.
    h.press(&["Escape"]);
    h.wait("the menu closes", &|| menu().is_none());
    h.press(&["Shift_L+F10"]);
    h.wait("the menu again", &|| menu().is_some());
    sentinel(&h);
    open.activate_action("viewer-text.copy", None).unwrap();
    assert_eq!(copied(&h), "error one\ntwo\n");
    h.press(&["Escape"]);
    h.wait("the menu closes", &|| menu().is_none());
    assert!(
        crate::viewer::viewer_integration::inline_viewer_active(&h.window),
        "Escape closed the menu only"
    );
    h.press(&["Escape"]);
    h.wait("viewer closed", &|| {
        !crate::viewer::viewer_integration::inline_viewer_active(&h.window)
    });
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn copy_in_quick_view_and_the_panel_keeps_its_keys() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("copyquick", ViewerOpenIn::WindowOverlay, &setup);
    h.select("app.log");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let ready = || {
        h.window.quick_view_state().borrow().is_some()
            && descendants(&quick_view_root(&h)).iter().any(|widget| {
                widget.widget_name().starts_with("viewer-line-") && widget.is_mapped()
            })
    };
    h.wait("quick view text", &ready);
    h.press(&["Tab"]);
    assert!(crate::viewer::viewer_integration::quick_view_has_focus(
        &h.window
    ));
    // Nothing selected: not the file of the panel.
    sentinel(&h);
    h.press(&["Control_L+c"]);
    Harness::pump(Duration::from_millis(300));
    assert_eq!(read_clipboard(&h), SENTINEL);
    assert_eq!(select_and_copy(&h), "error one\ntwo\n");
    let side = h.window.active();
    assert!(h.window.marks_of(side).is_empty(), "no file was marked");
    // Escape goes back to the panel and clears the selection.
    h.press(&["Escape"]);
    assert!(h.focus_in_panel());
    assert!(!drawn(&quick_view_root(&h)));
    // The panel's keys act on files.
    sentinel(&h);
    h.press(&["Control_L+a"]);
    h.wait("marked", &|| !h.window.marks_of(side).is_empty());
    h.press(&["Control_L+c"]);
    let files = copied(&h);
    assert!(
        files.contains("lines.txt") && !files.contains("error one"),
        "{files}"
    );
}
