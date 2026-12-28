//! Selecting part of the document: the mouse, and Shift with the keys that
//! move.

use super::copy_tests::*;
use super::*;

fn setup(work: &std::path::Path, _: &mut ConfigStore) {
    use std::fmt::Write as _;
    let mut text = String::from("alpha beta_2, gamma\nsecond line\nthird line\n");
    for number in 3..600 {
        let _ = writeln!(text, "row {number}");
    }
    std::fs::write(work.join("words.txt"), text).unwrap();
    std::fs::write(
        work.join("long.txt"),
        format!("{}\nshort\n", "word ".repeat(100)),
    )
    .unwrap();
    std::fs::write(
        work.join("doc.md"),
        "# Title\n\nSome *text*.\n\n```\nlet a = 1;\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\nLast one.\n",
    )
    .unwrap();
    // The longest line shown whole, as minified JSON.
    let minified = "{\"k\":[1,2,3]},".repeat(65_000 / 14);
    std::fs::write(work.join("minified.txt"), format!("{minified}\n")).unwrap();
    std::fs::write(work.join("chunks.txt"), format!("{minified}\n").repeat(20)).unwrap();
    let mut links = String::from("See [jump](#far-away) and the tail of it.\n\n");
    for number in 0..80 {
        let _ = writeln!(links, "Paragraph {number}.\n");
    }
    links.push_str("## Far away\n\nThe end.\n");
    std::fs::write(work.join("links.md"), links).unwrap();
    std::fs::write(work.join("grow.txt"), "alpha\nbeta\ngamma\n").unwrap();
    let pixbuf =
        gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 200, 150).unwrap();
    pixbuf.fill(0x3584_e4ff);
    pixbuf.savev(work.join("picture.png"), "png", &[]).unwrap();
    std::fs::write(work.join("bytes.bin"), (0..=255).collect::<Vec<u8>>()).unwrap();
}

pub(super) fn open_inline_with(h: &Harness, file: &str) {
    h.select(file);
    h.press(&["F3"]);
    h.wait("viewer open", &|| {
        crate::viewer::viewer_integration::inline_viewer_active(&h.window)
    });
    Harness::pump(Duration::from_millis(600));
}

fn open_inline(id: &str, file: &str) -> Harness {
    let h = Harness::with_setup(id, ViewerOpenIn::WindowOverlay, &setup);
    open_inline_with(&h, file);
    h
}

/// The label that draws the text of `unit` from its byte `base`.
fn label(h: &Harness, unit: u64, base: usize) -> gtk::Label {
    label_in(h, &|| root(h), unit, base)
}

pub(super) fn label_in(
    h: &Harness,
    root: &dyn Fn() -> gtk::Widget,
    unit: u64,
    base: usize,
) -> gtk::Label {
    let name = format!("sel:{unit}:{base}");
    // The pages that are not shown have rows of the same places.
    let shown = || {
        descendants(&root())
            .into_iter()
            .filter(|widget| widget.widget_name() == name.as_str() && widget.is_mapped())
            .find_map(|widget| widget.downcast::<gtk::Label>().ok())
    };
    h.wait(&name, &|| shown().is_some());
    shown().unwrap()
}

/// The point just right of the start of the character at byte `at`.
pub(super) fn point(h: &Harness, label: &gtk::Label, at: usize) -> (f64, f64) {
    let index = label.layout().index_to_pos(i32::try_from(at).unwrap());
    let (x, y) = label.layout_offsets();
    let scale = f64::from(gtk::pango::SCALE);
    let origin = label
        .compute_point(&h.window, &gtk::graphene::Point::new(0.0, 0.0))
        .unwrap();
    (
        f64::from(origin.x()) + f64::from(x) + f64::from(index.x()) / scale + 1.0,
        f64::from(origin.y()) + f64::from(y) + f64::from(index.y() + index.height() / 2) / scale,
    )
}

pub(super) fn mouse(h: &Harness, (x, y): (f64, f64), mode: &str) {
    let (dx, dy) = crate::tests::test_input::surface_offset(&h.window);
    let mut command = crate::tests::test_input::command("send_click");
    command
        .arg((x + dx).round().to_string())
        .arg((y + dy).round().to_string())
        .arg(mode);
    assert!(command.status().expect("python3").success(), "click failed");
    Harness::pump(Duration::from_millis(250));
}

/// Clicks count as one double click when they come quickly after each other;
/// this keeps separate ones apart.
pub(super) fn apart() {
    Harness::pump(Duration::from_millis(600));
}

pub(super) fn drag(h: &Harness, from: (f64, f64), to: (f64, f64)) {
    apart();
    mouse(h, from, "press");
    mouse(
        h,
        (f64::midpoint(from.0, to.0), f64::midpoint(from.1, to.1)),
        "move",
    );
    mouse(h, to, "move");
    mouse(h, to, "release");
}

pub(super) fn copy(h: &Harness) -> String {
    sentinel(h);
    h.press(&["Control_L+c"]);
    copied(h)
}

fn nothing_copied(h: &Harness) {
    sentinel(h);
    h.press(&["Control_L+c"]);
    Harness::pump(Duration::from_millis(300));
    assert_eq!(read_clipboard(h), SENTINEL);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn select_with_the_mouse() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = open_inline("selectmouse", "words.txt");
    let first = label(&h, 0, 0);
    let third = label(&h, 2, 0);
    drag(&h, point(&h, &first, 6), point(&h, &third, 5));
    assert!(drawn(&root(&h)));
    assert_eq!(copy(&h), "beta_2, gamma\nsecond line\nthird");
    screenshot("select-drag");
    // Backwards.
    drag(&h, point(&h, &third, 5), point(&h, &first, 6));
    assert_eq!(copy(&h), "beta_2, gamma\nsecond line\nthird");
    // A click removes it, Shift+click selects from there.
    apart();
    mouse(&h, point(&h, &label(&h, 1, 0), 0), "click");
    assert!(!drawn(&root(&h)));
    nothing_copied(&h);
    apart();
    mouse(&h, point(&h, &third, 5), "shift");
    assert_eq!(copy(&h), "second line\nthird");
    apart();
    mouse(&h, point(&h, &first, 5), "shift");
    assert_eq!(copy(&h), " beta_2, gamma\n");
    // A word, a line.
    apart();
    mouse(&h, point(&h, &first, 8), "double");
    assert_eq!(copy(&h), "beta_2");
    apart();
    mouse(&h, point(&h, &first, 8), "triple");
    assert_eq!(copy(&h), "alpha beta_2, gamma");
    // Below the view the text scrolls on, as long as the button is held.
    let from = point(&h, &first, 0);
    let content = stack(&root(&h));
    let bounds = content.compute_bounds(&h.window).unwrap();
    let below = (from.0 + 40.0, f64::from(bounds.y() + bounds.height()) - 2.0);
    apart();
    mouse(&h, from, "press");
    mouse(&h, (below.0, below.1 - 60.0), "move");
    mouse(&h, below, "move");
    let scroll = h.text_scroll();
    let value = || scroll.vadjustment().value();
    h.wait("scrolled on", &|| value() > 0.0);
    Harness::pump(Duration::from_millis(1500));
    mouse(&h, below, "release");
    let stopped = value();
    Harness::pump(Duration::from_millis(400));
    assert!(
        (value() - stopped).abs() < 0.5,
        "no scrolling after release"
    );
    let text = copy(&h);
    let lines = text.lines().count();
    assert!(
        // The view holds about thirty.
        text.starts_with("alpha beta_2") && lines > 45,
        "{lines} lines"
    );
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn select_with_the_keys() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = open_inline("selectkeys", "words.txt");
    // Nothing clicked: from the top line in view.
    h.press(&["Shift_L+Down"]);
    assert_eq!(copy(&h), "alpha beta_2, gamma\n");
    h.press(&["Shift_L+End"]);
    assert_eq!(copy(&h), "alpha beta_2, gamma\nsecond line");
    apart();
    mouse(&h, point(&h, &label(&h, 0, 0), 6), "click");
    h.press(&["Shift_L+Right", "Shift_L+Right", "Shift_L+Right"]);
    assert_eq!(copy(&h), "bet");
    h.press(&["Shift_L+Left"]);
    assert_eq!(copy(&h), "be");
    h.press(&["Control_L+Shift_L+Right"]);
    assert_eq!(copy(&h), "beta_2");
    h.press(&["Shift_L+Home"]);
    assert_eq!(copy(&h), "alpha ");
    h.press(&["Shift_L+Left"]);
    assert_eq!(copy(&h), "alpha ");
    h.press(&["Shift_L+Down", "Shift_L+Down", "Shift_L+Up"]);
    assert_eq!(copy(&h), "beta_2, gamma\n");
    // Right goes over the end of a line.
    h.press(&["Shift_L+Up", "Shift_L+End", "Shift_L+Right"]);
    assert_eq!(copy(&h), "beta_2, gamma\n");
    // A page, and more than a page.
    h.press(&["Shift_L+Page_Down"]);
    Harness::pump(Duration::from_millis(400));
    let page = copy(&h).lines().count();
    assert!(page > 10, "{page}");
    for pages in 2..=3 {
        h.press(&["Shift_L+Page_Down"]);
        Harness::pump(Duration::from_millis(400));
        let now = copy(&h).lines().count();
        assert!(now > pages * (page - 3), "{pages} pages: {now}, one {page}");
    }
    assert!(h.text_window().0 > 0, "the view follows");
    for _ in 0..3 {
        h.press(&["Shift_L+Page_Up"]);
    }
    Harness::pump(Duration::from_millis(400));
    assert!(copy(&h).lines().count() <= 2);
    // Down to the end of the document, and to its start.
    h.press(&["Control_L+Shift_L+End"]);
    h.wait("the end", &|| h.text_window().1 >= 599);
    let text = copy(&h);
    assert!(
        text.starts_with("beta_2, gamma\n") && text.ends_with("row 599\n"),
        "{}",
        &text[text.len().saturating_sub(40)..]
    );
    h.press(&["Control_L+Shift_L+Home"]);
    assert_eq!(copy(&h), "alpha ");
    // The plain keys scroll and leave the selection alone.
    h.press(&["End"]);
    h.wait("the end again", &|| h.text_window().1 >= 599);
    assert_eq!(copy(&h), "alpha ");
    // Scrolled away: the key goes back to it.
    h.press(&["Shift_L+Right"]);
    Harness::pump(Duration::from_millis(600));
    assert_eq!(copy(&h), "lpha ");
    assert_eq!(h.text_window().0, 1, "back at the first line");

    // A wrapped line goes by the rows on screen.
    h.press(&["Escape"]);
    h.select("long.txt");
    h.press(&["F3"]);
    Harness::pump(Duration::from_millis(600));
    if !h.wrap_button().is_active() {
        h.press(&["w"]);
        Harness::pump(Duration::from_millis(500));
    }
    h.press(&["Shift_L+Down"]);
    let row = copy(&h);
    assert!(
        row.len() > 20 && row.len() < 400 && row.starts_with("word "),
        "one row: {row:?}"
    );
    h.press(&["Shift_L+End"]);
    let two = copy(&h);
    assert!(two.len() > row.len() && two.len() <= 2 * row.len() + 10);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn select_in_documents_and_hex() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = open_inline("selectdoc", "doc.md");
    h.press(&["3"]);
    let title = label(&h, 0, 0);
    let last = label(&h, 5, 0);
    drag(&h, point(&h, &title, 2), point(&h, &last, 4));
    assert_eq!(
        copy(&h),
        "tle\n\nSome text.\n\nlet a = 1;\n\na\tb\n1\t2\n\nLast"
    );
    screenshot("select-document-drag");
    // Cells of a table, and a word in one.
    let b = label(&h, 3, 2);
    drag(&h, point(&h, &label(&h, 3, 0), 0), point(&h, &b, 1));
    assert_eq!(copy(&h), "a\tb");
    apart();
    mouse(&h, point(&h, &label(&h, 1, 0), 6), "double");
    assert_eq!(copy(&h), "text");
    h.press(&["Shift_L+Down"]);
    assert!(copy(&h).starts_with("text.\n\n"));
    // The button that copies a code block still does.
    let button = find_named(&root(&h), "document-copy").expect("the copy button");
    let origin = button
        .compute_bounds(&h.window)
        .expect("the button's place");
    sentinel(&h);
    apart();
    mouse(
        &h,
        (
            f64::from(origin.x() + origin.width() / 2.0),
            f64::from(origin.y() + origin.height() / 2.0),
        ),
        "click",
    );
    assert_eq!(copied(&h).trim_end(), "let a = 1;");

    h.press(&["Escape"]);
    h.select("bytes.bin");
    h.press(&["F3"]);
    Harness::pump(Duration::from_millis(600));
    h.press(&["2"]);
    Harness::pump(Duration::from_millis(500));
    // Sixteen bytes a row.
    h.press(&["Shift_L+Down"]);
    let hex = copy(&h);
    assert!(
        hex.starts_with("0000000000000000  00 01 02 ") && hex.lines().count() == 1,
        "{hex}"
    );
    h.press(&["Shift_L+Down", "Shift_L+Down"]);
    assert_eq!(copy(&h).lines().count(), 3);
    let view = descendants(&root(&h))
        .into_iter()
        .find_map(|widget| widget.downcast::<gtk::TextView>().ok())
        .expect("the hex view");
    let origin = view.compute_bounds(&h.window).unwrap();
    let place = |line: i32, column: i32| {
        let found = view.iter_location(&view.buffer().iter_at_line_offset(line, column).unwrap());
        let (x, y) =
            view.buffer_to_window_coords(gtk::TextWindowType::Widget, found.x(), found.y());
        (
            f64::from(origin.x()) + f64::from(x) + 1.0,
            f64::from(origin.y()) + f64::from(y + found.height() / 2),
        )
    };
    drag(&h, place(1, 18), place(3, 20));
    let dragged = copy(&h);
    assert!(
        dragged.starts_with("10 11 ") && dragged.lines().count() == 3,
        "{dragged}"
    );
}

/// A motion of a drag and a redraw stay fast on the longest lines.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn select_drag_is_fast_on_long_lines() {
    use crate::viewer::viewer_widget::select_input::timing;
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = open_inline("selectlong", "minified.txt");
    for (name, wrap) in [("minified.txt", false), ("chunks.txt", true)] {
        if h.viewer_title() != name {
            h.press(&["Escape"]);
            h.select(name);
            h.press(&["F3"]);
            Harness::pump(Duration::from_millis(600));
        }
        if h.wrap_button().is_active() != wrap {
            h.press(&["w"]);
        }
        Harness::pump(Duration::from_millis(800));
        let bounds = h.text_scroll().compute_bounds(&h.window).unwrap();
        let at = |x: f32, y: f32| {
            (
                f64::from(bounds.x() + bounds.width() * x),
                f64::from(bounds.y() + bounds.height() * y),
            )
        };
        apart();
        mouse(&h, at(0.2, 0.01), "press");
        timing::take();
        for step in [0.3_f32, 0.4, 0.5, 0.6, 0.7, 0.8] {
            mouse(&h, at(step, step.min(0.5) - 0.28), "move");
        }
        let (motion, draw) = timing::take();
        mouse(&h, at(0.8, 0.2), "release");
        println!("TIMING {name} wrap {wrap}: motion {motion:?}, draw {draw:?}");
        assert!(drawn(&root(&h)));
        assert!(motion > Duration::ZERO, "the drag moved");
        let limit = Duration::from_millis(100);
        assert!(motion < limit && draw < limit, "{motion:?} {draw:?}");
    }
}

fn primary(h: &Harness) -> String {
    let found: Rc<RefCell<Option<Option<String>>>> = Rc::default();
    let slot = found.clone();
    h.window
        .primary_clipboard()
        .read_text_async(gtk::gio::Cancellable::NONE, move |result| {
            slot.replace(Some(result.ok().flatten().map(Into::into)));
        });
    h.wait("the primary selection", &|| found.borrow().is_some());
    found.take().flatten().unwrap_or_default()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn select_next_to_links_and_search_matches() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = open_inline("selectlinks", "links.md");
    h.press(&["3"]);
    let first = label(&h, 0, 0);
    let scroll = first
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>()
        .unwrap();
    // A drag that starts next to the link selects, also as the primary
    // selection.
    drag(&h, point(&h, &first, 9), point(&h, &first, 16));
    assert_eq!(copy(&h), "and the");
    h.wait("the primary selection", &|| primary(&h) == "and the");
    assert!(scroll.vadjustment().value() < 1.0);
    // A click on the link still follows it.
    apart();
    // The pointer rests on the link first, as with a hand.
    mouse(&h, point(&h, &first, 5), "move");
    mouse(&h, point(&h, &first, 5), "click");
    h.wait("the link is followed", &|| {
        scroll.vadjustment().value() > 100.0
    });

    h.press(&["Escape"]);
    open_inline_with(&h, "words.txt");
    let line = label(&h, 0, 0);
    drag(&h, point(&h, &line, 0), point(&h, &line, 5));
    // The search moves and marks; the selection stays.
    h.press(&["Control_L+f"]);
    let search = h.search_entry();
    search.set_text("row 20");
    search.emit_activate();
    h.wait("the match", &|| h.text_window().0 > 1);
    let first_match = h.text_window().0;
    search.emit_activate();
    h.wait("the next match", &|| h.text_window().0 > first_match);
    // Out of the field: its text first, then the field.
    h.press(&["Escape"]);
    h.press(&["Escape"]);
    assert!(drawn(&root(&h)));
    assert_eq!(copy(&h), "alpha");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn select_with_the_mouse_in_quick_view() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("selectquick", ViewerOpenIn::WindowOverlay, &setup);
    h.select("words.txt");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let side = h.window.active();
    let line = label_in(&h, &|| quick_view_root(&h), 0, 0);
    let focused = || crate::viewer::viewer_integration::quick_view_has_focus(&h.window);
    assert!(!focused());
    mouse(&h, point(&h, &line, 2), "click");
    assert!(focused(), "a click gives the quick view the focus");
    drag(&h, point(&h, &line, 6), point(&h, &line, 12));
    assert_eq!(copy(&h), "beta_2");
    assert!(h.window.marks_of(side).is_empty());
    h.press(&["Escape"]);
    assert!(h.focus_in_panel());
    h.press(&["Control_L+a"]);
    h.wait("the panel keys work", &|| {
        !h.window.marks_of(side).is_empty()
    });
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn select_keys_never_reach_the_files_of_the_panel() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("selectnofiles", ViewerOpenIn::WindowOverlay, &setup);
    let side = h.window.active();
    let untouched = |what: &str| {
        // Nothing selected: Ctrl+C copies nothing.
        nothing_copied(&h);
        assert!(
            h.window.marks_of(side).is_empty(),
            "{what}: a file was marked"
        );
        h.press(&["Control_L+a"]);
        h.press(&["Control_L+c"]);
        Harness::pump(Duration::from_millis(300));
        assert!(
            h.window.marks_of(side).is_empty(),
            "{what}: a file was marked"
        );
    };
    open_inline_with(&h, "words.txt");
    nothing_copied(&h);
    h.press(&["Escape"]);
    open_inline_with(&h, "picture.png");
    untouched("the inline picture");
    assert_eq!(read_clipboard(&h), SENTINEL);
    h.press(&["Escape"]);
    h.select("picture.png");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    Harness::pump(Duration::from_millis(800));
    h.press(&["Tab"]);
    assert!(crate::viewer::viewer_integration::quick_view_has_focus(
        &h.window
    ));
    untouched("the picture in quick view");
    assert_eq!(read_clipboard(&h), SENTINEL);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn select_keys_in_a_viewer_window_leave_the_panel_alone() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("selectnowin", ViewerOpenIn::SeparateWindow, &setup);
    let side = h.window.active();
    for name in ["words.txt", "picture.png"] {
        h.open(name);
        nothing_copied(&h);
        h.press(&["Control_L+a"]);
        assert!(
            h.window.marks_of(side).is_empty(),
            "{name}: a file was marked"
        );
        h.press(&["Escape"]);
        h.assert_closed("viewer closed");
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn select_holds_while_the_file_changes() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = open_inline("selectreload", "grow.txt");
    let path = h.work.join("grow.txt");
    let says = |part: &str| {
        descendants(&root(&h)).iter().any(|widget| {
            widget.is_mapped()
                && widget
                    .downcast_ref::<gtk::Label>()
                    .is_some_and(|label| label.text().contains(part))
        })
    };
    let append = |text: &str| {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(text.as_bytes()).unwrap();
    };
    let replace = |text: &str| {
        let new = path.with_extension("new");
        std::fs::write(&new, text).unwrap();
        std::fs::rename(new, &path).unwrap();
    };
    h.press(&["Shift_L+Down"]);
    assert_eq!(copy(&h), "alpha\n");
    // More at the end: the selection is where it was.
    append("delta\n");
    h.wait("the new line", &|| says("delta"));
    assert!(drawn(&root(&h)));
    assert_eq!(copy(&h), "alpha\n");
    // Written anew: it is gone.
    replace("x\n");
    h.wait("the new text", &|| !says("delta"));
    Harness::pump(Duration::from_millis(300));
    assert!(!drawn(&root(&h)));
    nothing_copied(&h);
    // In the middle of a drag, too.
    replace("one two\nthree\nfour\n");
    h.wait("more text", &|| says("three"));
    Harness::pump(Duration::from_millis(300));
    let from = point(&h, &label(&h, 0, 0), 0);
    let to = point(&h, &label(&h, 2, 0), 3);
    apart();
    mouse(&h, from, "press");
    mouse(&h, to, "move");
    replace("z\n");
    h.wait("the short text", &|| !says("three"));
    mouse(&h, (to.0 + 20.0, to.1), "move");
    mouse(&h, (to.0 + 20.0, to.1), "release");
    assert!(!drawn(&root(&h)));
    nothing_copied(&h);
}
