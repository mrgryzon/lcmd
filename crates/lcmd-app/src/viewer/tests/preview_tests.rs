//! The Preview mode, and the rendered view of Markdown.

use crate::tests::patience::PATIENCE;
use std::fmt::Write as _;

use crate::viewer::document_view::OPENED;

use super::*;

const SAMPLE: &str = "\
# A sample document

Text with *emphasis*, **strong**, ~~struck~~ and `inline code`, a \
[web link](https://example.org/page), <span>inline HTML</span> and a note.[^note] \
A bare address: https://example.org/a_b?x=1&y=2 (also www.example.org).
<!-- a comment that is not shown -->

## Lists and tasks

- first item
- second item
  1. nested number
  2. another, with a much longer text that has to wrap onto a second line in a narrow view
- [x] a task that is done
- [ ] a task that is open

> A quotation.
>
> > Quoted twice.

```rust
/// Code with the colours of its language.
fn main() {
    let answer = 42;
    println!(\"a very long line of code that wraps instead of widening the page {answer}\");
}
```

| Name | Size | What it is for, in words that wrap when the view is narrow |
|:-----|-----:|:---:|
| a.txt | 1 | a file |
| picture.png | 123456 | a picture of the folder |

---

<div>
A block of HTML.
</div>

![A blue square](img/blue.png)

![From the web](https://example.org/x.png)

[^note]: The footnote itself.
";

const LINKS: &str = "\
# Links

[web](http://example.org/a) [mail](mailto:a@example.org) [local](other.md) \
[file](file:///etc/passwd) [script](javascript:alert(1)) [down](#far-below)

FILLER

## Far below

The end.
";

const PICTURES: &str = "\
![ok](img/blue.png)

![outside](../secret.png)

![link out](out.png)

![absolute](/etc/hostname.png)

![missing](none.png)

![device](zero.png)

![web](http://example.org/a.png)
";

fn save_png(path: &std::path::Path) {
    let pixbuf =
        gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 160, 60).unwrap();
    pixbuf.fill(0x3584_e4ff);
    pixbuf.savev(path, "png", &[]).unwrap();
}

/// A long document with tables and code, for the screenshots.
const DOCUMENT: &str = include_str!("../../../../../docs/DISK_IMAGES.md");

/// A code block of several pieces, the second one long enough to scroll.
fn long_code() -> String {
    let code = (0..100).fold(String::new(), |mut code, n| {
        let _ = writeln!(code, "line {n} of a long block");
        code
    });
    format!(
        "Before.\n\n```\n{code}```\n\nAfter with `code`, http://example.org/bare and www.example.org.\n"
    )
}

/// Sections numbered so that a place can be told: heading `n` starts at line
/// `4 * n` (from 0).
fn sections(count: usize) -> String {
    (0..count).fold(String::new(), |mut text, n| {
        let _ = write!(text, "## Section {n}\n\nbody of section {n}\n\n");
        text
    })
}

fn documents(work: &std::path::Path, _: &mut ConfigStore) {
    std::fs::create_dir_all(work.join("img")).unwrap();
    save_png(&work.join("img/blue.png"));
    save_png(&work.parent().unwrap().join("secret.png"));
    save_png(&work.join("photo.png"));
    // Without the links those two pictures are simply missing; on Windows the
    // links that must not be followed are checked by hand.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../secret.png", work.join("out.png")).unwrap();
        std::os::unix::fs::symlink("/dev/zero", work.join("zero.png")).unwrap();
    }
    std::fs::write(work.join("sample.md"), SAMPLE).unwrap();
    std::fs::write(work.join("document.md"), DOCUMENT).unwrap();
    std::fs::write(work.join("long.md"), long_code()).unwrap();
    std::fs::write(work.join("other.md"), "other\n").unwrap();
    std::fs::write(
        work.join("links.md"),
        LINKS.replace("FILLER", &"filler\n\n".repeat(200)),
    )
    .unwrap();
    std::fs::write(work.join("pictures.md"), PICTURES).unwrap();
    std::fs::write(work.join("sections.md"), sections(300)).unwrap();
    std::fs::write(work.join("z-huge.md"), sections(40_000)).unwrap();
    std::fs::write(
        work.join("z-deep.md"),
        format!("start\n\n{}end\n", "> ".repeat(100_000)),
    )
    .unwrap();
    crate::tests::test_input::write_zip(
        &work.join("y.zip"),
        &[("inner.md", "# Inside\n\n![here](img/blue.png)\n")],
    );
}

fn root(h: &Harness) -> gtk::Widget {
    viewer_root(h)
}

fn button(root: &gtk::Widget) -> gtk::ToggleButton {
    find_named(root, "viewer-mode-preview")
        .and_downcast()
        .expect("the Preview button")
}

fn status(root: &gtk::Widget) -> String {
    find_named(root, "viewer-status")
        .and_downcast::<gtk::Label>()
        .expect("status")
        .text()
        .into()
}

/// The texts of the labels on screen in the document.
fn texts(root: &gtk::Widget) -> Vec<String> {
    find_named(root, "viewer-document-scroll").map_or_else(Vec::new, |scroll| {
        descendants(&scroll)
            .into_iter()
            .filter(WidgetExt::is_mapped)
            .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
            .map(|label| label.text().to_string())
            .collect()
    })
}

fn has_text(root: &gtk::Widget, part: &str) -> bool {
    texts(root).iter().any(|text| text.contains(part))
}

/// The text of the block at the top of the view.
fn top_text(root: &gtk::Widget) -> String {
    let Some(scroll) = find_named(root, "viewer-document-scroll") else {
        return String::new();
    };
    descendants(&scroll)
        .into_iter()
        .filter(|widget| widget.widget_name().starts_with("document-block-") && widget.is_mapped())
        .filter_map(|widget| {
            let bounds = widget.compute_bounds(&scroll)?;
            (bounds.y() + bounds.height() > 1.0).then_some((bounds.y(), widget))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, widget)| {
            descendants(&widget)
                .into_iter()
                .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
                .map(|label| label.text().to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn open_preview(h: &Harness, name: &str, part: &str) {
    h.open(name);
    h.press(&["3"]);
    h.wait(part, &|| has_text(&root(h), part));
}

fn close(h: &Harness) {
    h.press(&["Escape"]);
    h.assert_closed("viewer closed");
}

fn preview_scenario(id: &str, open_in: ViewerOpenIn) {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(id, open_in, &documents);

    // A file without a preview has no button, and 3 says so.
    h.open("a.txt");
    assert!(!button(&root(&h)).is_visible());
    h.press(&["3"]);
    h.wait("no preview", &|| {
        status(&root(&h)) == "This file has no preview"
    });
    assert!(mode_active(&root(&h), "viewer-mode-text"));
    close(&h);

    // Markdown opens as text, with the button.
    h.open("sample.md");
    let content = root(&h);
    assert!(mode_active(&content, "viewer-mode-text"));
    assert!(button(&content).is_visible());
    assert_eq!(button(&content).label().as_deref(), Some("Preview"));
    assert_eq!(
        button(&content).tooltip_text().as_deref(),
        Some("Preview (3)")
    );
    h.press(&["3"]);
    h.wait("rendered", &|| has_text(&root(&h), "A sample document"));
    let content = root(&h);
    assert!(mode_active(&content, "viewer-mode-preview"));
    assert!(status(&content).ends_with("sample.md — preview"));
    for part in [
        "emphasis, strong, struck and inline code, a web link",
        "<span>inline HTML</span>",
        "nested number",
        "Quoted twice.",
        "fn main()",
    ] {
        assert!(has_text(&content, part), "{part}: {:?}", texts(&content));
    }
    assert!(!has_text(&content, "a comment"));
    h.press(&["End"]);
    h.wait("the table", &|| has_text(&root(&h), "What it is for"));
    h.press(&["Home"]);
    h.wait("the top", &|| has_text(&root(&h), "A sample document"));
    let content = root(&h);
    let heading = descendants(&content)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
        .find(|label| label.text() == "A sample document")
        .expect("heading");
    assert_eq!(heading.accessible_role(), gtk::AccessibleRole::Heading);
    // The page is never wider than the view.
    let scroll = find_named(&content, "viewer-document-scroll")
        .and_downcast::<gtk::ScrolledWindow>()
        .unwrap();
    assert!(scroll.hadjustment().upper() <= scroll.hadjustment().page_size() + 0.5);
    // The text is selectable, and rows are no focus stops of their own.
    assert!(heading.is_selectable());
    // Nothing runs while the document just shows. On a loaded machine the
    // frames of the scrolling above take longer than a second to end, so a
    // quiet second is waited for; something that never stops draws about 55
    // frames in each.
    let clock = scroll.frame_clock().expect("frame clock");
    let deadline = std::time::Instant::now() + PATIENCE;
    loop {
        let before = clock.frame_counter();
        Harness::pump(Duration::from_secs(1));
        let frames = clock.frame_counter() - before;
        if frames < 10 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{frames} frames while idle"
        );
    }

    // Back to the text and again.
    h.press(&["1"]);
    h.wait("text", &|| mode_active(&root(&h), "viewer-mode-text"));
    h.press(&["3"]);
    h.wait("preview", &|| mode_active(&root(&h), "viewer-mode-preview"));
    close(&h);

    // The type is remembered, and the next Markdown file opens rendered.
    assert_eq!(
        h.window.config_snapshot().view_memory.viewer,
        [("md".to_owned(), "preview".to_owned())]
    );
    h.open("other.md");
    h.wait("rendered", &|| has_text(&root(&h), "other"));
    assert!(mode_active(&root(&h), "viewer-mode-preview"));
    h.press(&["1"]);
    close(&h);

    // A picture opens in the preview, with its controls.
    h.open("photo.png");
    let content = root(&h);
    assert!(mode_active(&content, "viewer-mode-preview"));
    assert!(find_named(&content, "viewer-full-screen").is_some_and(|w| w.is_mapped()));
    assert!(!find_named(&content, "viewer-document-scroll").is_some_and(|w| w.is_mapped()));
    h.press(&["3"]);
    assert!(mode_active(&root(&h), "viewer-mode-preview"));
    close(&h);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn inline_viewer_previews_markdown() {
    preview_scenario("previewinline", ViewerOpenIn::WindowOverlay);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn separate_viewer_previews_markdown() {
    preview_scenario("previewsep", ViewerOpenIn::SeparateWindow);
}

fn link_label(root: &gtk::Widget) -> gtk::Label {
    descendants(root)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
        .find(|label| label.text().starts_with("web mail"))
        .expect("the links")
}

fn opened() -> Vec<String> {
    OPENED.with(|opened| std::mem::take(&mut *opened.borrow_mut()))
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preview_links_open_only_addresses_and_jump_to_headings() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("previewlinks", ViewerOpenIn::SeparateWindow, &documents);
    open_preview(&h, "links.md", "web mail");
    assert_eq!(opened(), [""; 0], "nothing is opened on its own");
    let label = link_label(&root(&h));
    let markup = label.label();
    assert!(
        markup.contains("title=\"file:///etc/passwd\""),
        "the target is the tooltip: {markup}"
    );
    let activate = |target: &str| label.emit_by_name::<bool>("activate-link", &[&target]);
    assert!(activate("http://example.org/a"), "GTK must not open it");
    assert!(activate("mailto:a@example.org"));
    assert_eq!(opened(), ["http://example.org/a", "mailto:a@example.org"]);
    for target in [
        "other.md",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "mailto:a@example.org?attach=/etc/passwd",
    ] {
        assert!(activate(target));
        assert_eq!(status(&root(&h)), target);
    }
    assert_eq!(opened(), [""; 0]);

    // Tab reaches the links and Enter opens the one with the focus.
    let focused = |h: &Harness| h.viewer_focus().as_ref() == Some(label.upcast_ref());
    for _ in 0..8 {
        if focused(&h) {
            break;
        }
        h.press(&["Tab"]);
    }
    assert!(focused(&h), "Tab reaches the links");
    eprintln!(
        "focus uri {:?} {:?}",
        label.current_uri(),
        label.selection_bounds()
    );
    h.press(&["Return"]);
    assert_eq!(opened(), ["http://example.org/a"]);

    // A heading further down comes to the top (or as far as the view goes).
    assert!(activate("#far-below"));
    h.wait("jumped", &|| {
        has_text(&root(&h), "Far below") && has_text(&root(&h), "The end.")
    });
    assert!(!has_text(&root(&h), "web mail"));
    h.press(&["Home"]);
    h.wait("top", &|| has_text(&root(&h), "web mail"));
    h.press(&["End"]);
    h.wait("end", &|| has_text(&root(&h), "The end."));
    close(&h);
    h.window.close();
}

fn picture_count(root: &gtk::Widget) -> usize {
    descendants(root)
        .into_iter()
        .filter(|widget| widget.widget_name() == "document-picture")
        .filter(|holder| {
            descendants(holder)
                .iter()
                .any(gtk::prelude::ObjectExt::is::<gtk::Picture>)
        })
        .count()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preview_loads_only_pictures_of_the_documents_folder() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("previewpictures", ViewerOpenIn::SeparateWindow, &documents);
    open_preview(&h, "pictures.md", "web (picture not loaded)");
    h.wait("the local picture", &|| picture_count(&root(&h)) == 1);
    h.wait("the others refused", &|| {
        [
            "outside", "link out", "absolute", "missing", "device", "web",
        ]
        .iter()
        .all(|name| has_text(&root(&h), &format!("{name} (picture not loaded)")))
    });
    assert_eq!(picture_count(&root(&h)), 1);
    Harness::pump(Duration::from_millis(500));
    let picture = descendants(&root(&h))
        .into_iter()
        .find(|widget| {
            widget.is::<gtk::Picture>()
                && widget
                    .parent()
                    .is_some_and(|parent| parent.widget_name() == "document-picture")
        })
        .expect("the picture");
    assert_eq!((picture.width(), picture.height()), (160, 60));
    close(&h);

    // A member of an archive is previewed, without pictures.
    h.select("y.zip");
    h.window.activate_selected();
    h.wait("archive listed", &|| {
        h.window
            .panel(h.window.active())
            .entries()
            .iter()
            .any(|entry| entry.name == "inner.md")
    });
    open_preview(&h, "inner.md", "Inside");
    h.wait("not loaded", &|| {
        has_text(&root(&h), "here (picture not loaded)")
    });
    assert_eq!(picture_count(&root(&h)), 0);
    close(&h);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preview_and_text_keep_the_place_and_search_uses_the_text() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("previewplace", ViewerOpenIn::SeparateWindow, &documents);
    h.open("sections.md");
    for _ in 0..4 {
        h.press(&["Page_Down"]);
    }
    let top = |h: &Harness| {
        crate::viewer::viewer_widget::top_visible_line(&h.text_list(), &h.text_scroll())
    };
    let line = top(&h).expect("a line on top");
    assert!(line > 50, "scrolled: {line}");
    h.press(&["3"]);
    // The section of that line (four lines a section), whichever of its two
    // blocks.
    let section = line / 4;
    h.wait("the same place", &|| {
        let text = top_text(&root(&h));
        text == format!("Section {section}") || text == format!("body of section {section}")
    });
    // Further on, and back to the text.
    for _ in 0..3 {
        h.press(&["Page_Down"]);
    }
    Harness::pump(Duration::from_millis(300));
    let shown = top_text(&root(&h));
    let section: u64 = shown
        .rsplit(' ')
        .next()
        .and_then(|number| number.parse().ok())
        .unwrap_or_else(|| panic!("a section on top: {shown}"));
    assert!(section > line / 4);
    h.press(&["1"]);
    h.wait("the text at the same place", &|| {
        top(&h).is_some_and(|line| (section * 4..section * 4 + 4).contains(&line))
    });

    // Ctrl+F in the preview searches the text.
    h.press(&["3"]);
    h.wait("preview", &|| mode_active(&root(&h), "viewer-mode-preview"));
    Harness::pump(Duration::from_millis(300));
    h.press(&["Control_L+f"]);
    h.wait("text", &|| mode_active(&root(&h), "viewer-mode-text"));
    let entry = h.search_entry();
    h.wait("search bar", &|| entry.is_mapped());
    entry.set_text("body of section 250");
    h.press(&["Return"]);
    h.wait("found", &|| {
        top(&h).is_some_and(|line| (990..=1002).contains(&line))
    });
    // With a query, F3 in the preview searches the text, also without a match.
    // Esc clears the query, a second one leaves the entry.
    h.press(&["Escape"]);
    h.press(&["Escape"]);
    h.press(&["3"]);
    h.wait("preview again", &|| {
        mode_active(&root(&h), "viewer-mode-preview")
    });
    Harness::pump(Duration::from_millis(300));
    entry.set_text("nowhere to be found");
    h.press(&["F3"]);
    h.wait("no match", &|| status(&root(&h)) == "No match found");
    assert!(mode_active(&root(&h), "viewer-mode-text"));
    h.wait("the text shows", &|| {
        h.text_list().model().unwrap().n_items() > 0
    });
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preview_of_large_and_hostile_documents_stays_quick() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("previewlarge", ViewerOpenIn::SeparateWindow, &documents);
    let started = Instant::now();
    open_preview(&h, "z-huge.md", "Section 0");
    assert!(started.elapsed() < Duration::from_secs(10), "slow preview");
    let rows = |h: &Harness| {
        descendants(&root(h))
            .into_iter()
            .filter(|widget| widget.widget_name().starts_with("document-block-"))
            .count()
    };
    assert!(rows(&h) < 400, "rows are built on demand: {}", rows(&h));
    assert!(status(&root(&h)).ends_with("preview, not complete"));
    let started = Instant::now();
    h.press(&["End"]);
    h.wait("the end", &|| has_text(&root(&h), "left out"));
    for keys in ["Page_Up", "Page_Up", "Up", "Down", "Home"] {
        h.press(&[keys]);
    }
    h.wait("the top", &|| has_text(&root(&h), "Section 0"));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "slow scrolling"
    );
    assert!(rows(&h) < 400, "{}", rows(&h));
    h.press(&["1"]);
    close(&h);
    open_preview(&h, "z-deep.md", "start");
    h.wait("said", &|| has_text(&root(&h), "nested too deeply"));
    h.press(&["1"]);
    close(&h);
    h.window.close();
}

fn preview_shots(id: &str, theme: &str, skin: Option<&str>, name: &str) {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(id, ViewerOpenIn::WindowOverlay, &documents);
    h.window
        .save_config_setting("appearance.theme", &theme)
        .unwrap();
    if let Some(skin) = skin {
        h.window
            .save_config_setting("appearance.skin", &skin)
            .unwrap();
    }
    Harness::pump(Duration::from_millis(800));
    open_preview(&h, "sample.md", "A sample document");
    Harness::pump(Duration::from_millis(700));
    screenshot(&format!("preview-{name}"));
    h.press(&["End"]);
    Harness::pump(Duration::from_millis(700));
    screenshot(&format!("preview-{name}-end"));
    h.press(&["1"]);
    close(&h);

    open_preview(&h, "document.md", "Disk images: scope");
    Harness::pump(Duration::from_millis(700));
    screenshot(&format!("preview-{name}-document"));
    h.press(&["Page_Down"]);
    h.press(&["Page_Down"]);
    Harness::pump(Duration::from_millis(700));
    screenshot(&format!("preview-{name}-document-more"));
    h.press(&["1"]);
    close(&h);

    // Quick View, narrow.
    h.select("sample.md");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let quick = || quick_view_root(&h);
    h.wait("text in the quick view", &|| {
        mode_active(&quick(), "viewer-mode-text") && button(&quick()).is_visible()
    });
    h.window.set_default_size(360, 760);
    button(&quick()).emit_clicked();
    h.wait("rendered", &|| has_text(&quick(), "A sample document"));
    Harness::pump(Duration::from_millis(900));
    screenshot(&format!("preview-{name}-quick"));
    let scroll = find_named(&quick(), "viewer-document-scroll")
        .and_downcast::<gtk::ScrolledWindow>()
        .unwrap();
    assert!(scroll.hadjustment().upper() <= scroll.hadjustment().page_size() + 0.5);
    assert!(scroll.width() < 400, "{}", scroll.width());
    scroll
        .vadjustment()
        .set_value(scroll.vadjustment().page_size() * 1.9);
    Harness::pump(Duration::from_millis(700));
    screenshot(&format!("preview-{name}-quick-more"));
    assert_eq!(
        h.window.config_snapshot().view_memory.quick_view,
        [("md".to_owned(), "preview".to_owned())]
    );
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preview_screenshots_light_and_quick_view() {
    preview_shots("previewshotlight", "light", None, "light");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preview_screenshots_dark_and_quick_view() {
    preview_shots("previewshotdark", "dark", None, "dark");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preview_screenshots_ledger_skin() {
    preview_shots("previewshotledger", "light", Some("ledger"), "ledger");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preview_screenshots_pixels_skin() {
    preview_shots("previewshotpixels", "dark", Some("pixels"), "pixels");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preview_screenshots_high_contrast() {
    preview_shots("previewshothighcontrast", "dark", None, "high-contrast");
}

/// The widgets with the CSS class `class` shown in the document, from the top.
fn shown(root: &gtk::Widget, class: &str) -> Vec<(f32, f32, gtk::Widget)> {
    let scroll = find_named(root, "viewer-document-scroll").expect("the document");
    let mut found: Vec<_> = descendants(&scroll)
        .into_iter()
        .filter(|widget| widget.has_css_class(class) && widget.is_mapped())
        .filter_map(|widget| {
            let bounds = widget.compute_bounds(&scroll)?;
            Some((bounds.y(), bounds.y() + bounds.height(), widget))
        })
        .collect();
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    found
}

fn label_with(root: &gtk::Widget, part: &str) -> gtk::Label {
    descendants(root)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
        .find(|label| label.is_mapped() && label.text().contains(part))
        .unwrap_or_else(|| panic!("{part}"))
}

fn clipboard_text(h: &Harness) -> String {
    let text = std::rc::Rc::new(std::cell::RefCell::new(None));
    let found = text.clone();
    h.window
        .clipboard()
        .read_text_async(gtk::gio::Cancellable::NONE, move |result| {
            found.replace(result.ok().flatten());
        });
    h.wait("the clipboard", &|| text.borrow().is_some());
    text.take().map(Into::into).unwrap_or_default()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preview_joins_the_pieces_of_a_code_block_and_copies_all_of_it() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("previewcode", ViewerOpenIn::SeparateWindow, &documents);
    open_preview(&h, "long.md", "line 0 of");
    // Scroll until the first join is on screen.
    let scroll = find_named(&root(&h), "viewer-document-scroll")
        .and_downcast::<gtk::ScrolledWindow>()
        .unwrap();
    for _ in 0..8 {
        if shown(&root(&h), "document-code").len() >= 2 {
            break;
        }
        scroll
            .vadjustment()
            .set_value(scroll.vadjustment().value() + 150.0);
        Harness::pump(Duration::from_millis(200));
    }
    let boxes = shown(&root(&h), "document-code");
    assert!(boxes.len() >= 2, "several pieces: {}", boxes.len());
    let pitch = |widget: &gtk::Widget| {
        let label = widget.first_child().and_downcast::<gtk::Label>().unwrap();
        let layout = label.layout();
        f64::from(layout.pixel_size().1) / f64::from(layout.line_count())
    };
    for pair in boxes.windows(2) {
        assert!(
            (pair[0].1 - pair[1].0).abs() < 0.5,
            "no gap: {} {}",
            pair[0].1,
            pair[1].0
        );
        assert!(pair[0].2.has_css_class("joined-after"));
        assert!(pair[1].2.has_css_class("joined-before"));
        assert!((pitch(&pair[0].2) - pitch(&pair[1].2)).abs() < 0.01);
    }
    assert!(!boxes[0].2.has_css_class("joined-before"));
    // The pointer over a later piece shows the button of the block too.
    let motion = boxes[1]
        .2
        .observe_controllers()
        .into_iter()
        .filter_map(Result::ok)
        .find_map(|controller| controller.downcast::<gtk::EventControllerMotion>().ok())
        .expect("the pointer is watched");
    let copy_shown = || {
        shown(&root(&h), "document-copy")
            .iter()
            .any(|(_, _, button)| button.has_css_class("shown"))
    };
    motion.emit_by_name::<()>("enter", &[&1.0, &1.0]);
    assert!(copy_shown());
    motion.emit_by_name::<()>("leave", &[]);
    assert!(!copy_shown());

    // One button for the block, at its start, hidden until wanted.
    h.press(&["Home"]);
    h.wait("the top", &|| has_text(&root(&h), "line 0 of"));
    let buttons = shown(&root(&h), "document-copy");
    assert_eq!(buttons.len(), 1);
    let button = buttons[0].2.clone().downcast::<gtk::Button>().unwrap();
    assert_eq!(button.tooltip_text().as_deref(), Some("Copy"));
    assert!(button.opacity() > 0.99, "hidden by CSS, not the widget");
    button.emit_clicked();
    let expected = (0..100)
        .map(|n| format!("line {n} of a long block"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(clipboard_text(&h), expected);
    // It takes the keyboard focus, and copies with Enter.
    h.window.clipboard().set_text("");
    assert!(button.grab_focus());
    Harness::pump(Duration::from_millis(400));
    screenshot("preview-code-copy");
    h.press(&["Return"]);
    Harness::pump(Duration::from_millis(200));
    assert_eq!(clipboard_text(&h), expected);

    // Bare addresses are links.
    h.press(&["End"]);
    h.wait("the end", &|| has_text(&root(&h), "After with"));
    let label = label_with(&root(&h), "After with");
    let markup = label.label();
    assert!(
        markup.contains("href=\"http://www.example.org\""),
        "{markup}"
    );
    opened();
    assert!(label.emit_by_name::<bool>("activate-link", &[&"http://example.org/bare"]));
    assert_eq!(opened(), ["http://example.org/bare"]);
    close(&h);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preview_inline_code_background_follows_the_colour_scheme() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("previewtint", ViewerOpenIn::SeparateWindow, &documents);
    let theme = |name: &str| {
        h.window
            .save_config_setting("appearance.theme", &name)
            .unwrap();
    };
    theme("light");
    Harness::pump(Duration::from_millis(500));
    open_preview(&h, "sample.md", "A sample document");
    let tint = || {
        let markup = label_with(&root(&h), "emphasis").label().to_string();
        let at = markup.find("background=\"").expect("a background") + "background=\"".len();
        markup[at..at + 7].to_owned()
    };
    let light = tint();
    theme("dark");
    h.wait("the colours of the dark style", &|| tint() != light);
    close(&h);
    h.window.close();
}

/// Views remembered by an earlier version, which called the preview "image".
fn old_memory(work: &std::path::Path, store: &mut ConfigStore) {
    documents(work, store);
    std::fs::write(work.join("plain.txt"), "# Not Markdown by name\n").unwrap();
    std::fs::write(
        work.join("latin.md"),
        b"# Gr\xfc\xdfe\n\ntext \xf3\n".as_slice(),
    )
    .unwrap();
    store
        .config_mut()
        .view_memory
        .viewer
        .push(("md".into(), "image".into()));
    store.save().unwrap();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preview_follows_old_memory_the_chosen_syntax_and_encoding() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("previewold", ViewerOpenIn::SeparateWindow, &old_memory);
    h.open("other.md");
    h.wait("rendered", &|| has_text(&root(&h), "other"));
    assert!(mode_active(&root(&h), "viewer-mode-preview"));
    close(&h);

    // Markdown chosen in the Syntax list has a preview too.
    h.open("plain.txt");
    let content = root(&h);
    assert!(!button(&content).is_visible());
    let list = find_named(&content, "viewer-syntax")
        .and_downcast::<gtk::DropDown>()
        .unwrap();
    let model = list.model().and_downcast::<gtk::StringList>().unwrap();
    let markdown = (0..model.n_items())
        .find(|&at| model.string(at).is_some_and(|name| name == "Markdown"))
        .expect("Markdown in the list");
    list.set_selected(markdown);
    h.wait("the button", &|| button(&root(&h)).is_visible());
    button(&root(&h)).emit_clicked();
    h.wait("rendered", &|| has_text(&root(&h), "Not Markdown by name"));
    // Plain text takes no preview away from what the file is, and it was not
    // Markdown: the button goes.
    list.set_selected(1);
    h.wait("text again", &|| {
        !button(&root(&h)).is_visible() && mode_active(&root(&h), "viewer-mode-text")
    });
    close(&h);

    // Another encoding keeps the preview.
    h.open("latin.md");
    h.wait("rendered", &|| {
        mode_active(&root(&h), "viewer-mode-preview")
    });
    let dropdown = descendants(&root(&h))
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::MenuButton>().ok())
        .find_map(|button| button.popover())
        .and_then(|popover| {
            descendants(popover.upcast_ref())
                .into_iter()
                .find_map(|widget| widget.downcast::<gtk::DropDown>().ok())
        })
        .expect("the encoding list");
    // KOI8-R
    dropdown.set_selected(9);
    h.wait("in the chosen encoding", &|| {
        mode_active(&root(&h), "viewer-mode-preview") && has_text(&root(&h), "text \u{421}")
    });
    h.window.close();
}

fn tables(work: &std::path::Path, _: &mut ConfigStore) {
    let long = "a sentence that goes on and on ".repeat(20);
    std::fs::write(
        work.join("short.md"),
        "| name | Mmmm | WWW | ok |\n|---|---|---|---|\n| a | b | c | d |\n| WW | mm | M | 1 |\n",
    )
    .unwrap();
    std::fs::write(
        work.join("wide.md"),
        format!("| name | text | more |\n|---|---|---|\n| one | {long} | {long} |\n"),
    )
    .unwrap();
}

/// The cells of the table in view: their text, lines and right edge.
fn cells(h: &Harness) -> Vec<(String, i32, f32)> {
    let root = root(h);
    descendants(&root)
        .into_iter()
        .filter(|widget| widget.has_css_class("document-row") && widget.is_mapped())
        .flat_map(|row| {
            descendants(&row)
                .into_iter()
                .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
        })
        .map(|label| {
            let right = label
                .compute_bounds(&root)
                .map_or(0.0, |bounds| bounds.x() + bounds.width());
            (label.text().into(), label.layout().line_count(), right)
        })
        .collect()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn preview_tables_do_not_break_short_words() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("previewtables", ViewerOpenIn::SeparateWindow, &tables);
    open_preview(&h, "short.md", "Mmmm");
    let short = cells(&h);
    assert_eq!(short.len(), 12, "{short:?}");
    assert!(short.iter().all(|cell| cell.1 == 1), "{short:?}");
    screenshot("preview-short-columns");
    close(&h);
    // A table wider than the view shares its width: long cells wrap, the
    // short column does not, and nothing sticks out.
    open_preview(&h, "wide.md", "sentence");
    let wide = cells(&h);
    let width = root(&h).width();
    assert!(wide.iter().any(|cell| cell.1 > 1), "{wide:?}");
    assert!(
        wide.iter()
            .filter(|cell| cell.0 == "name" || cell.0 == "one")
            .all(|cell| cell.1 == 1),
        "{wide:?}"
    );
    #[allow(clippy::cast_precision_loss)] // Pixels.
    let limit = width as f32;
    assert!(wide.iter().all(|cell| cell.2 <= limit), "{width}: {wide:?}");
}
