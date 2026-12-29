use crate::tests::patience::PATIENCE;
use std::io::BufRead;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Instant;

use super::controls::{ScrollKey, scroll_key};
use super::loading::{detect_mode, looks_binary};
use super::modes::{format_hex, hex_max_top};
use super::text::{parse_hex, printable};
use super::*;

const TEST_NAME: &str = "viewer_widget::tests::viewer_ui_load_search_encoding_image_and_cancel";
const XVFB_CHILD: &str = "LCMD_VIEWER_WIDGET_TEST_XVFB_CHILD";

struct Xvfb(Child);

impl Drop for Xvfb {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run_with_xvfb() {
    assert!(
        std::env::var_os(XVFB_CHILD).is_none(),
        "GTK could not connect to the test Xvfb display"
    );
    // A fresh test process is needed because GTK initialization already failed.
    let mut server = Xvfb(
        Command::new("Xvfb")
            .args([
                "-displayfd",
                "1",
                "-screen",
                "0",
                "640x480x24",
                "-nolisten",
                "tcp",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .expect("GTK has no usable display and Xvfb could not be started"),
    );
    let mut display = String::new();
    std::io::BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut display)
        .expect("could not read Xvfb display number");
    let display = display.trim();
    assert!(
        !display.is_empty() && display.bytes().all(|byte| byte.is_ascii_digit()),
        "Xvfb did not provide a display number"
    );
    let status = Command::new(std::env::current_exe().unwrap())
        .args([TEST_NAME, "--exact", "--nocapture"])
        .env("DISPLAY", format!(":{display}"))
        .env("GDK_BACKEND", "x11")
        .env(XVFB_CHILD, "1")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("XAUTHORITY")
        .status()
        .expect("could not start viewer UI test on Xvfb");
    assert!(status.success(), "viewer UI test on Xvfb failed: {status}");
}

#[track_caller]
fn wait(context: &glib::MainContext, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "viewer UI operation timed out");
        while context.pending() {
            context.iteration(false);
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn descendants(root: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
    let mut widgets = vec![root.as_ref().clone()];
    let mut index = 0;
    while index < widgets.len() {
        let mut child = widgets[index].first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            widgets.push(widget);
        }
        index += 1;
    }
    widgets
}

#[test]
fn hex_dump_has_offsets_and_ascii() {
    assert_eq!(
        format_hex(0x10, b"A\0!"),
        "0000000000000010  41 00 21                                         A.!\n"
    );
}

#[test]
fn printable_replaces_nul_only() {
    assert_eq!(printable("a\0b\u{FFFD}\t"), "a\u{2400}b\u{FFFD}\t");
    assert!(matches!(printable("plain"), std::borrow::Cow::Borrowed(_)));
}

#[test]
fn hex_scrolling_stops_at_the_last_full_page() {
    // 100 bytes are 7 rows; a 4-row view starts at most at row 3 (byte 48).
    assert_eq!(hex_max_top(100, 4), 48);
    assert_eq!(hex_max_top(100, 10), 0);
    assert_eq!(hex_max_top(0, 4), 0);
    assert_eq!(hex_max_top(16 * 1024 * 1024, 30), (1024 * 1024 - 30) * 16);
}

#[test]
fn scroll_keys_are_recognised_without_stealing_chords() {
    use gtk::gdk::{Key, ModifierType};
    let none = ModifierType::empty();
    assert_eq!(scroll_key(Key::Up, none), Some(ScrollKey::LineUp));
    assert_eq!(scroll_key(Key::Page_Down, none), Some(ScrollKey::PageDown));
    assert_eq!(scroll_key(Key::KP_Home, none), Some(ScrollKey::Start));
    assert_eq!(
        scroll_key(Key::End, ModifierType::CONTROL_MASK),
        Some(ScrollKey::End)
    );
    assert_eq!(scroll_key(Key::Up, ModifierType::CONTROL_MASK), None);
    assert_eq!(scroll_key(Key::Down, ModifierType::ALT_MASK), None);
    assert_eq!(scroll_key(Key::a, none), None);
}

#[test]
fn every_offered_encoding_is_known() {
    let path = std::env::temp_dir().join(format!("viewer-encodings-{}", std::process::id()));
    std::fs::write(&path, b"text\n").unwrap();
    for label in &ENCODINGS[1..] {
        ViewerFile::open_with_label(&path, label)
            .unwrap_or_else(|error| panic!("{label}: {error}"));
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn parses_hex_search_bytes() {
    assert_eq!(parse_hex("DE ad\nBE EF").unwrap(), [0xDE, 0xAD, 0xBE, 0xEF]);
    assert!(parse_hex("ABC").is_err());
}

#[test]
fn detects_binary_but_not_text_or_utf16_bom() {
    assert!(looks_binary(b"\0\x01\x02"));
    assert!(!looks_binary(b"ordinary text\n"));
    assert!(!looks_binary(&[0xFF, 0xFE, 0x41, 0]));
    let mode = |bytes: &[u8], name: &str| detect_mode(bytes, name.as_ref());
    assert_eq!(mode(b"\x89PNG\r\n\x1a\n", "a"), ViewerMode::Preview);
    assert_eq!(mode(b"\0\x01", "a.png"), ViewerMode::Hex);
    assert_eq!(mode(b"hello", "a.svg"), ViewerMode::Text);
    // SVG is told from other XML by its content.
    assert_eq!(mode(b"<svg>", "a.xml"), ViewerMode::Preview);
    assert_eq!(
        mode(b"<?xml version='1.0'?><note/>", "a.xml"),
        ViewerMode::Text
    );
    assert_eq!(mode(b"<html><svg/></html>", "a.svg"), ViewerMode::Text);
}

#[test]
#[allow(clippy::too_many_lines)] // One GTK thread exercises the complete widget lifecycle.
fn viewer_ui_load_search_encoding_image_and_cancel() {
    if gtk::init().is_err() {
        run_with_xvfb();
        return;
    }
    let context = glib::MainContext::default();
    let base = PathBuf::from("target").join(format!("viewer-widget-test-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    let text = base.join("text.txt");
    std::fs::write(&text, b"one\none\ncaf\xe9\n").unwrap();
    let viewer = ViewerWidget::new(&text);
    // Allocate the viewer independently of the display's maximum window size.
    let fixed = gtk::Fixed::new();
    fixed.put(viewer.widget(), 0.0, 0.0);
    viewer.root.set_size_request(900, 500);
    let window = gtk::Window::builder()
        .default_width(600)
        .default_height(500)
        .child(&fixed)
        .build();
    window.present();
    wait(&context, || {
        viewer.inner.file.borrow().is_some() && viewer.inner.store.n_items() > 0
    });

    // One slim toolbar row; the search row stays folded away until asked for.
    let toolbar = viewer.root.first_child().unwrap();
    assert!(!viewer.inner.search_bar.is_search_mode());
    for width in [900, 620] {
        viewer.root.set_size_request(width, 500);
        wait(&context, || viewer.root.width() == width);
        assert!(
            toolbar.height() <= 48,
            "toolbar is {}px tall",
            toolbar.height()
        );
        for widget in descendants(&toolbar) {
            if widget.is_mapped() && widget.is::<gtk::Button>() {
                let bounds = widget.compute_bounds(&toolbar).unwrap();
                assert!(bounds.x() >= 0.0 && bounds.y() >= 0.0);
                assert!(f64::from(bounds.x() + bounds.width()) <= f64::from(width));
                assert!(f64::from(bounds.y() + bounds.height()) <= f64::from(toolbar.height()));
            }
        }
    }
    viewer.root.set_size_request(900, 500);
    wait(&context, || viewer.root.width() == 900);
    let encoding = descendants(&viewer.root)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::DropDown>().ok())
        .find(|dropdown| dropdown.tooltip_text().as_deref() == Some("Text encoding"))
        .expect("encoding dropdown");
    let index = ENCODINGS
        .iter()
        .position(|label| *label == "windows-1252")
        .unwrap();
    encoding.set_selected(u32::try_from(index).unwrap());
    wait(&context, || {
        viewer
            .inner
            .file
            .borrow()
            .as_ref()
            .is_some_and(|file| file.encoding().name() == "windows-1252")
            && viewer.inner.store.n_items() == 3
    });
    assert!(viewer.inner.store.string(2).unwrap().contains("café"));
    viewer.inner.search.set_text("one");
    perform_search(&viewer.inner, false);
    wait(&context, || {
        viewer
            .inner
            .last_match
            .borrow()
            .as_ref()
            .is_some_and(|m| m.2 == 0)
            && !viewer.inner.busy.get()
    });
    assert_eq!(viewer.inner.highlight.get(), Some((0, 0, 3)));
    perform_search(&viewer.inner, false);
    wait(&context, || {
        viewer
            .inner
            .last_match
            .borrow()
            .as_ref()
            .is_some_and(|m| m.2 == 4)
            && !viewer.inner.busy.get()
    });
    perform_search(&viewer.inner, true);
    wait(&context, || {
        viewer
            .inner
            .last_match
            .borrow()
            .as_ref()
            .is_some_and(|m| m.2 == 0)
            && !viewer.inner.busy.get()
    });
    set_mode(&viewer.inner, ViewerMode::Hex);
    go_to_offset(&viewer.inner, 4);
    wait(&context, || !viewer.inner.busy.get());
    assert!(
        viewer
            .inner
            .hex_view
            .buffer()
            .text(
                &viewer.inner.hex_view.buffer().start_iter(),
                &viewer.inner.hex_view.buffer().end_iter(),
                false
            )
            .starts_with("0000000000000004")
    );

    let image = base.join("image.png");
    std::fs::write(
        &image,
        [
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 2, 0, 0, 0, 144, 119, 83, 222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 156, 99, 248, 207,
            192, 0, 0, 3, 1, 1, 0, 201, 254, 146, 239, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96,
            130,
        ],
    )
    .unwrap();
    let picture = ViewerWidget::new(&image);
    let image_window = gtk::Window::builder()
        .default_width(400)
        .default_height(300)
        .child(picture.widget())
        .build();
    image_window.present();
    wait(&context, || picture.inner.image.paintable().is_some());
    assert_eq!(picture.inner.mode.get(), ViewerMode::Preview);
    // The toggle group follows the (auto-detected) mode.
    let active: Vec<bool> = picture
        .inner
        .mode_buttons
        .iter()
        .map(gtk::ToggleButton::is_active)
        .collect();
    assert_eq!(active, [false, false, true, false, false]);
    picture.inner.image_rotation.set(90);
    apply_image_transform(&picture.inner);
    assert!(picture.inner.image.paintable().is_some());

    start_open(&viewer.inner, "invalid-encoding".into(), true);
    wait(&context, || {
        viewer.inner.status.text().starts_with("Cannot open file")
    });
    start_open(&viewer.inner, String::new(), false);
    let deadline = Instant::now() + PATIENCE;
    let queued = loop {
        if let Ok(event) = viewer.inner.receiver.borrow().try_recv()
            && matches!(event.1, Event::Open(Ok(_)))
        {
            break event;
        }
        assert!(Instant::now() < deadline, "open result was not queued");
        thread::sleep(Duration::from_millis(5));
    };
    viewer.inner.sender.send(queued).unwrap();
    viewer.cancel();
    assert!(viewer.inner.receiver.borrow().try_recv().is_err());
    for _ in 0..50 {
        while context.pending() {
            context.iteration(false);
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert!(viewer.inner.file.borrow().is_none());
    window.close();
    image_window.close();
    drop(viewer);
    drop(picture);
    std::fs::remove_dir_all(base).unwrap();
}

fn binary_fixtures(base: &Path) -> Vec<PathBuf> {
    let mut state = 0x1234_5678_u32;
    let mut random = |count: usize| -> Vec<u8> {
        (0..count)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            })
            .collect()
    };
    let mut paths = Vec::new();
    let small = base.join("random.bin");
    let mut data = vec![0, 1, 2, 0xFF, 0xFE, 0xC3, 0x28, 0];
    data.extend(random(20_000));
    std::fs::write(&small, data).unwrap();
    paths.push(small);
    let big = base.join("big.bin");
    std::fs::write(&big, random(48 * 1024 * 1024)).unwrap();
    paths.push(big);
    let elf = Path::new("/usr/bin/ls");
    if elf.is_file() {
        let copy = base.join("ls-copy");
        std::fs::copy(elf, &copy).unwrap();
        paths.push(copy);
    }
    let lines = base.join("nul-lines.bin");
    let mut data = Vec::new();
    for index in 0..5000_u32 {
        data.extend_from_slice(&[0, 0xE2, 0x82, b'a', 0xFF, b'\n']);
        data.extend_from_slice(index.to_string().as_bytes());
    }
    std::fs::write(&lines, data).unwrap();
    paths.push(lines);
    paths
}

/// Opens binary files, switches to text and back (also while indexing) and
/// keeps the main loop running; any panic in a glib callback aborts the process.
#[test]
#[ignore = "opens GTK windows; run on a headless display"]
fn binary_files_switch_to_text_without_crashing() {
    gtk::init().expect("GTK needs a display");
    let context = glib::MainContext::default();
    let base = std::env::temp_dir().join(format!("viewer-binary-test-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    for path in binary_fixtures(&base) {
        for quick in [false, true] {
            let viewer = ViewerWidget::new(&path);
            let window = gtk::Window::builder()
                .default_width(700)
                .default_height(500)
                .child(viewer.widget())
                .build();
            window.present();
            if !quick {
                wait(&context, || viewer.inner.file.borrow().is_some());
                wait(&context, || !viewer.inner.busy.get());
            }
            for round in 0..4 {
                set_mode(&viewer.inner, ViewerMode::Text);
                if !quick || round % 2 == 1 {
                    wait(&context, || {
                        viewer.inner.file.borrow().is_none() || viewer.inner.store.n_items() > 0
                    });
                }
                set_mode(&viewer.inner, ViewerMode::Hex);
                for _ in 0..5 {
                    context.iteration(false);
                    thread::sleep(Duration::from_millis(3));
                }
            }
            set_mode(&viewer.inner, ViewerMode::Text);
            if viewer.inner.file.borrow().is_some() {
                wait(&context, || viewer.inner.store.n_items() > 0);
                let first = viewer.inner.store.string(0).unwrap();
                assert!(
                    first.chars().count() > 8 && !first.contains('\0'),
                    "unexpected text row {first:?}"
                );
                // Binary bytes are shown as replacement characters.
                assert!(
                    first.contains(['\u{FFFD}', '\u{2400}']) || first.is_ascii(),
                    "binary bytes are not visible in {first:?}"
                );
                if path.ends_with("nul-lines.bin") {
                    assert!(first.contains('\u{2400}'), "{first:?}");
                }
            }
            // Let the poll and worker events drain before closing.
            for _ in 0..40 {
                while context.pending() {
                    context.iteration(false);
                }
                thread::sleep(Duration::from_millis(5));
            }
            window.close();
            drop(viewer);
        }
    }
    std::fs::remove_dir_all(base).unwrap();
}
