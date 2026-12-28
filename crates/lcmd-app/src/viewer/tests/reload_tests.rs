//! The viewer and a file that changes while it is shown.

use std::{io::Write as _, path::Path};

use super::*;

fn append(path: &Path, text: &[u8]) {
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(text).unwrap();
}

/// The file written anew under its name, as editors do.
fn replace(path: &Path, text: &str) {
    let temporary = path.with_extension("new");
    std::fs::write(&temporary, text).unwrap();
    std::fs::rename(temporary, path).unwrap();
}

fn save_png(path: &Path, width: i32, height: i32) {
    let pixbuf =
        gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, width, height)
            .unwrap();
    pixbuf.fill(0x3584_e4ff);
    pixbuf.savev(path, "png", &[]).unwrap();
}

fn root(h: &Harness) -> gtk::Widget {
    viewer_root(h)
}

/// The loaded rows of the text view under `root`.
fn rows(root: &gtk::Widget) -> Vec<String> {
    let Some(scroll) = find_named(root, "viewer-text-scroll") else {
        return Vec::new();
    };
    let Some(model) = descendants(&scroll)
        .into_iter()
        .find_map(|widget| widget.downcast::<gtk::ListView>().ok())
        .and_then(|list| list.model())
    else {
        return Vec::new();
    };
    (0..model.n_items())
        .filter_map(|index| model.item(index).and_downcast::<gtk::StringObject>())
        .map(|item| item.string().to_string())
        .collect()
}

fn row_with(root: &gtk::Widget, part: &str) -> bool {
    rows(root).iter().any(|row| row.contains(part))
}

/// The number of the line at the top of the text view.
fn top_line(h: &Harness) -> u64 {
    let scroll = h.text_scroll();
    descendants(scroll.upcast_ref())
        .into_iter()
        .filter(WidgetExt::is_mapped)
        .filter_map(|widget| {
            let number: u64 = widget
                .widget_name()
                .strip_prefix("viewer-line-")?
                .parse()
                .ok()?;
            let bounds = widget.compute_bounds(&scroll)?;
            (bounds.y() + bounds.height() > 4.0).then_some(number)
        })
        .min()
        .unwrap_or(0)
}

fn at_bottom(h: &Harness) -> bool {
    let adjustment = h.text_scroll().vadjustment();
    adjustment.value() + adjustment.page_size() >= adjustment.upper() - 2.0
}

fn gone_banner(root: &gtk::Widget) -> bool {
    find_named(root, "viewer-gone")
        .and_downcast::<libadwaita::Banner>()
        .is_some_and(|banner| banner.is_revealed())
}

fn status_with(h: &Harness, part: &str) -> bool {
    descendants(&root(h))
        .into_iter()
        .filter(WidgetExt::is_mapped)
        .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
        .any(|label| label.text().contains(part))
}

fn close(h: &Harness) {
    h.press(&["Escape"]);
    if h.viewer_window().is_some() {
        h.press(&["Escape"]);
    }
    h.assert_closed("viewer closed");
}

/// The notice in dark and in a narrow window.
fn gone_screenshots(h: &Harness) {
    let theme = |theme: &str| {
        h.window
            .save_config_setting("appearance.theme", &theme)
            .unwrap();
        Harness::pump(Duration::from_millis(900));
    };
    theme("dark");
    screenshot("reload-gone-dark");
    h.window.set_default_size(360, 760);
    Harness::pump(Duration::from_millis(900));
    screenshot("reload-gone-360-dark");
    theme("light");
    screenshot("reload-gone-360-light");
    h.window.set_default_size(1100, 760);
    Harness::pump(Duration::from_millis(900));
}

fn text_scenario(id: &str, mode: ViewerOpenIn) {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::new(id, mode);

    // A file that grows gets the new lines.
    h.open("c.txt");
    h.wait("first line", &|| row_with(&root(&h), "third"));
    append(&h.work.join("c.txt"), b"fourth\n");
    h.wait("appended line", &|| row_with(&root(&h), "fourth"));
    // A line written in two parts is one line.
    append(&h.work.join("c.txt"), b"fif");
    h.wait("half a line", &|| row_with(&root(&h), "fif"));
    append(&h.work.join("c.txt"), b"th\n");
    h.wait("the whole line", &|| row_with(&root(&h), "fifth"));
    assert_eq!(rows(&root(&h)).len(), 3, "{:?}", rows(&root(&h)));

    // Deleted: what was read stays, with a notice; then it is back.
    std::fs::remove_file(h.work.join("c.txt")).unwrap();
    h.wait("notice", &|| gone_banner(&root(&h)));
    assert!(row_with(&root(&h), "fifth"), "what was read is kept");
    screenshot(&format!("{id}-gone"));
    if id == "reloadinline" {
        gone_screenshots(&h);
    }
    std::fs::write(h.work.join("c.txt"), "new file\n").unwrap();
    h.wait("new content", &|| row_with(&root(&h), "new file"));
    assert!(!gone_banner(&root(&h)));
    close(&h);

    // The place is kept, also when the file is written anew, and the search.
    h.open("zbig.txt");
    h.press(&["Page_Down", "Page_Down", "Page_Down"]);
    Harness::pump(Duration::from_millis(400));
    let top = top_line(&h);
    assert!(top > 30, "scrolled: {top}");
    h.press(&["Control_L+f"]);
    let search = h.search_entry();
    h.wait("search shown", &|| search.is_mapped());
    search.set_text("row 777");
    Harness::pump(Duration::from_millis(400));
    let top = top_line(&h);
    let path = h.work.join("zbig.txt");
    append(&path, b"row 20001\n");
    Harness::pump(Duration::from_millis(1500));
    assert_eq!(top_line(&h), top, "appending does not move the view");
    let changed: String = std::fs::read_to_string(&path)
        .unwrap()
        .replacen("row ", "ROW ", 100_000);
    replace(&path, &changed);
    h.wait("rewritten", &|| row_with(&root(&h), "ROW "));
    Harness::pump(Duration::from_millis(600));
    assert!(top_line(&h).abs_diff(top) <= 1, "{} {top}", top_line(&h));
    assert_eq!(search.text(), "row 777");
    assert!(search.is_mapped());
    h.press(&["Escape", "Escape"]);

    // At the end it stays at the end, also when more than a page comes.
    h.press(&["End"]);
    h.wait("end", &|| row_with(&root(&h), "20001") && at_bottom(&h));
    Harness::pump(Duration::from_millis(400));
    append(&path, b"one more\n");
    h.wait("followed", &|| {
        row_with(&root(&h), "one more") && at_bottom(&h)
    });
    Harness::pump(Duration::from_millis(600));
    let burst = (0..3000).fold(String::new(), |mut burst, n| {
        let _ = std::fmt::Write::write_fmt(&mut burst, format_args!("burst {n}\n"));
        burst
    });
    append(&path, burst.as_bytes());
    h.wait("followed a burst", &|| {
        row_with(&root(&h), "burst 2999") && at_bottom(&h)
    });

    // Written anew and shorter than the place shown, after a jump whose place
    // the status line still names.
    h.press(&["Control_L+End"]);
    h.wait("the place in the status line", &|| status_with(&h, "line "));
    replace(&path, "short\nfile\n");
    h.wait("short file", &|| {
        let rows = rows(&root(&h));
        rows.len() == 2 && rows[1].contains("file")
    });
    h.wait("no place that is gone", &|| status_with(&h, "2 lines"));
    // Emptied and filled again.
    std::fs::write(&path, "").unwrap();
    h.wait("empty", &|| {
        rows(&root(&h)).iter().all(|r| !r.contains("file"))
    });
    std::fs::write(&path, "again\n").unwrap();
    h.wait("filled", &|| row_with(&root(&h), "again"));
    close(&h);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn inline_viewer_reloads_a_changed_text() {
    text_scenario("reloadinline", ViewerOpenIn::WindowOverlay);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn separate_viewer_reloads_a_changed_text() {
    text_scenario("reloadseparate", ViewerOpenIn::SeparateWindow);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_reloads_hex_picture_preview_and_formatted_views() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("reloadviews", ViewerOpenIn::WindowOverlay, &|work, _| {
        save_png(&work.join("photo.png"), 160, 60);
        std::fs::write(work.join("notes.md"), "# Before\n").unwrap();
        std::fs::write(work.join("data.json"), "{\"state\": \"before\"}\n").unwrap();
    });

    h.open("zbig.bin");
    let adjustment = h.hex_adjustment();
    let end = adjustment.upper();
    append(&h.work.join("zbig.bin"), &[7; 1600]);
    h.wait("longer", &|| adjustment.upper() >= end + 100.0);
    assert_eq!(adjustment.value(), 0.0, "the start stays in view");
    h.press(&["End"]);
    let end = adjustment.upper();
    append(&h.work.join("zbig.bin"), &[7; 1600]);
    h.wait("followed", &|| {
        adjustment.upper() >= end + 100.0
            && adjustment.value() + adjustment.page_size() >= adjustment.upper()
    });
    close(&h);

    h.open("photo.png");
    let width = || {
        find_named(&root(&h), "viewer-image")
            .and_downcast::<gtk::Picture>()
            .and_then(|picture| picture.paintable())
            .map_or(0, |paintable| paintable.intrinsic_width())
    };
    h.wait("picture", &|| width() == 160);
    let temporary = h.work.join("photo.new");
    save_png(&temporary, 40, 30);
    std::fs::rename(temporary, h.work.join("photo.png")).unwrap();
    h.wait("new picture", &|| width() == 40);
    // Half written: the picture shown stays.
    std::fs::write(h.work.join("photo.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    Harness::pump(Duration::from_millis(1500));
    assert_eq!(width(), 40);
    close(&h);

    h.open("notes.md");
    h.press(&["3"]);
    h.wait("preview", &|| has_label(&root(&h), "Before"));
    replace(&h.work.join("notes.md"), "# After\n");
    h.wait("new preview", &|| has_label(&root(&h), "After"));
    assert!(mode_active(&root(&h), "viewer-mode-preview"));
    h.press(&["1"]);
    close(&h);

    h.open("data.json");
    find_named(&root(&h), "viewer-mode-formatted")
        .and_downcast::<gtk::ToggleButton>()
        .expect("formatted")
        .emit_clicked();
    h.wait("formatted", &|| row_with(&root(&h), "before"));
    replace(&h.work.join("data.json"), "{\"state\": \"after\"}\n");
    h.wait("formatted anew", &|| row_with(&root(&h), "after"));
    assert!(mode_active(&root(&h), "viewer-mode-formatted"));
    close(&h);
    h.window.close();
}

fn has_label(root: &gtk::Widget, part: &str) -> bool {
    find_named(root, "viewer-document-scroll").is_some_and(|scroll| {
        descendants(&scroll)
            .into_iter()
            .filter(WidgetExt::is_mapped)
            .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
            .any(|label| label.text().contains(part))
    })
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn quick_view_reloads_a_changed_file() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::new("reloadquick", ViewerOpenIn::WindowOverlay);
    h.select("c.txt");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let quick = || quick_view_root(&h);
    h.wait("quick view", &|| row_with(&quick(), "third"));
    append(&h.work.join("c.txt"), b"fourth\n");
    h.wait("appended", &|| row_with(&quick(), "fourth"));
    replace(&h.work.join("c.txt"), "anew\n");
    h.wait("anew", &|| row_with(&quick(), "anew"));
    h.window.close();
}
