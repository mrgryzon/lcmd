//! Searching round the file and reading logs: coloured, compressed, with
//! terminal codes and as JSON lines. Messages saved by Outlook, whose text is inside
//! the file, too.

use super::*;
use crate::archives::gui_tests::message_tests::outlook_builder;
use crate::tests::patience::PATIENCE;

/// The text of the viewer's status line.
fn status(h: &Harness) -> String {
    h.viewer_widget("viewer-status")
        .downcast::<gtk::Label>()
        .unwrap()
        .text()
        .into()
}

fn wait_status(h: &Harness, part: &str) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    while !status(h).contains(part) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {part:?}, the status is {:?}",
            status(h)
        );
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn twice(work: &std::path::Path, _: &mut ConfigStore) {
    let filler = "filler\n".repeat(60);
    std::fs::write(
        work.join("twice.txt"),
        format!("needle first\n{filler}needle last\n{filler}"),
    )
    .unwrap();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn search_goes_round_the_file_and_shift_enter_goes_back() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("searchround", ViewerOpenIn::SeparateWindow, &twice);
    h.open("twice.txt");
    h.press(&["Control_L+f"]);
    h.wait("search entry focused", &|| {
        h.viewer_focus()
            .is_some_and(|focus| focus.ancestor(gtk::Entry::static_type()).is_some())
    });
    h.search_entry().set_text("needle");
    h.press(&["Return"]);
    wait_status(&h, "Offset 0x0 — line 1");
    h.press(&["Return"]);
    wait_status(&h, "line 62");

    // Past the last match: from the top again, and said so.
    crate::a11y::take_announcements();
    h.press(&["Return"]);
    wait_status(&h, "Search continued from the top: offset 0x0, line 1");
    let heard = RefCell::new(Vec::new());
    h.wait("the wrap is said", &|| {
        heard.borrow_mut().extend(crate::a11y::take_announcements());
        !heard.borrow().is_empty()
    });
    assert_eq!(
        heard.into_inner(),
        ["Search continued from the top. Line 1: needle first"]
    );

    // Shift+Enter: the previous match, from the end of the file.
    h.press(&["Shift_L+Return"]);
    wait_status(&h, "Search continued from the end: offset 0x1B1, line 62");
    h.press(&["Shift_L+Return"]);
    wait_status(&h, "Offset 0x0 — line 1");
    h.press(&["Shift_L+KP_Enter"]);
    wait_status(&h, "from the end");
    // Enter goes on forwards.
    h.press(&["Return"]);
    wait_status(&h, "from the top");

    // A needle that is nowhere.
    h.search_entry().set_text("absent");
    h.press(&["Return"]);
    wait_status(&h, "No match found");
    h.press(&["Shift_L+Return"]);
    wait_status(&h, "No match found");

    // Hex bytes go round too ("first").
    h.search_entry().set_text("");
    h.press(&["Escape"]);
    h.press(&["2"]);
    wait_status(&h, "offset 0x0 of");
    h.search_entry().set_text("66 69 72 73 74");
    h.search_entry().emit_activate();
    wait_status(&h, "offset 0x7 of");
    h.search_entry().emit_activate();
    wait_status(&h, "Search continued from the top: offset 0x7");
    h.window.close();
}

/// The line of the boot log with its codes, and as shown.
const OK_LINE: &str = "[\x1b[0;32m  OK  \x1b[0m] Started \x1b[0;1;39mcron.service\x1b[0m.";
const OK_SHOWN: &str = "[  OK  ] Started cron.service.";

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_text_view_of_a_log_hides_colour_codes() {
    use lcmd_core::viewer::syntax::TokenKind;
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("sgr", ViewerOpenIn::WindowOverlay, &|work, _| {
        let log = format!("Welcome\n{OK_LINE}\n\x1b[2Jkept\n");
        std::fs::write(work.join("boot.log"), &log).unwrap();
        std::fs::write(work.join("script.sh"), &log).unwrap();
    });
    h.open("boot.log");
    let root = viewer_root(&h);
    let text = |root: &gtk::Widget, line| {
        row_label(root, line)
            .map(|label| label.text().to_string())
            .unwrap_or_default()
    };
    h.wait("the codes are hidden", &|| text(&root, 2) == OK_SHOWN);
    // Other control sequences stay what they were.
    assert_eq!(text(&root, 3), "\x1b[2Jkept");
    assert!(
        foregrounds(&row_label(&root, 2).unwrap()).contains(&(
            1,
            7,
            syntax_colour(TokenKind::Added)
        )),
        "green OK"
    );

    // The search looks through what is shown, and marks it there.
    let search = h.search_entry();
    search.set_text("[  OK  ] Started cron");
    search.emit_activate();
    wait_status(&h, "line 2");
    h.wait("the match is marked", &|| {
        row_label(&root, 2).is_some_and(|label| {
            foregrounds(&label)
                .iter()
                .any(|(start, end, _)| (*start, *end) == (0, 21))
        })
    });
    // What is selected and copied is what is shown.
    let label = row_label(&root, 2).unwrap();
    label.select_region(0, -1);
    label.activate_action("clipboard.copy", None).unwrap();
    let copied = glib::MainContext::default()
        .block_on(label.clipboard().read_text_future())
        .unwrap();
    assert_eq!(copied.unwrap(), OK_SHOWN);

    // Hex shows the bytes.
    h.press(&["2"]);
    let hex = h.viewer_window().unwrap();
    h.wait("hex with the codes", &|| {
        descendants(hex.upcast_ref())
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::TextView>().ok())
            .any(|view| {
                let buffer = view.buffer();
                let (start, end) = buffer.bounds();
                buffer.text(&start, &end, false).contains("5B 1B 5B 30 3B")
            })
    });
    h.press(&["Escape"]);
    h.assert_closed("closed");

    // A file that is no log shows everything.
    h.open("script.sh");
    let root = viewer_root(&h);
    h.wait("raw text", &|| text(&root, 2) == OK_LINE);
    h.window.close();
}

/// `data` as a gzip file (stored, not compressed).
fn gzip(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3];
    let mut blocks = data.chunks(60_000).peekable();
    while let Some(block) = blocks.next() {
        let length = u16::try_from(block.len()).unwrap();
        out.push(u8::from(blocks.peek().is_none()));
        out.extend_from_slice(&length.to_le_bytes());
        out.extend_from_slice(&(!length).to_le_bytes());
        out.extend_from_slice(block);
    }
    let crc = data.iter().fold(u32::MAX, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 & 0_u32.wrapping_sub(crc & 1))
        })
    });
    out.extend_from_slice(&(!crc).to_le_bytes());
    out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
    out
}

fn app_log() -> String {
    (1..=200).fold(String::new(), |mut text, n| {
        use std::fmt::Write as _;
        let _ = writeln!(text, "2026-12-25 10:00:00 ERROR app: request {n} failed");
        text
    })
}

/// `hello\n` as xz, its block header asking for a 1.5 GiB dictionary.
const XZ_HUGE_DICTIONARY: &[u8] = &[
    0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0x00, 0x01, 0x69, 0x22, 0xde, 0x36, 0x02, 0x00, 0x21, 0x01,
    0x25, 0x00, 0x00, 0x00, 0x3b, 0x78, 0x7b, 0x41, 0x01, 0x00, 0x05, 0x68, 0x65, 0x6c, 0x6c, 0x6f,
    0x0a, 0x00, 0x00, 0x00, 0x20, 0x30, 0x3a, 0x36, 0x00, 0x01, 0x1a, 0x06, 0xc5, 0xea, 0xc8, 0x79,
    0x90, 0x42, 0x99, 0x0d, 0x01, 0x00, 0x00, 0x00, 0x00, 0x01, 0x59, 0x5a,
];

fn compressed_logs(work: &std::path::Path, store: &mut ConfigStore) {
    std::fs::write(work.join("dict.log.xz"), XZ_HUGE_DICTIONARY).unwrap();
    let log = gzip(app_log().as_bytes());
    std::fs::write(work.join("app.log.1.gz"), &log).unwrap();
    std::fs::write(work.join("cut.log.gz"), &log[..log.len() / 2]).unwrap();
    std::fs::write(
        work.join("bad.log.gz"),
        b"\x1f\x8b\x08\0garbage that is no data",
    )
    .unwrap();
    std::fs::write(
        work.join("big.log.gz"),
        gzip(app_log().repeat(3).as_bytes()),
    )
    .unwrap();
    // An archive keeps what it showed.
    std::fs::write(work.join("logs.tar.gz"), &log).unwrap();
    store.set("archives.max_preview_bytes", 20_000_u32).unwrap();
}

/// The temporary copies the viewer made and has not removed.
fn temporaries() -> usize {
    std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("lcmd-member-")
        })
        .count()
}

fn shown_line(root: &gtk::Widget, number: u64) -> String {
    row_label(root, number)
        .map(|label| label.text().to_string())
        .unwrap_or_default()
}

fn hex_text(root: &gtk::Widget) -> String {
    descendants(root)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::TextView>().ok())
        .map(|view| {
            let buffer = view.buffer();
            let (start, end) = buffer.bounds();
            buffer.text(&start, &end, false).to_string()
        })
        .collect()
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_compressed_log_shows_the_text_inside() {
    use lcmd_core::viewer::syntax::TokenKind;
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("gzlog", ViewerOpenIn::SeparateWindow, &compressed_logs);
    let before = temporaries();
    h.open("app.log.1.gz");
    let root = viewer_root(&h);
    h.wait("the text inside", &|| {
        shown_line(&root, 1) == "2026-12-25 10:00:00 ERROR app: request 1 failed"
    });
    wait_status(&h, "app.log.1.gz (unpacked)");
    h.wait("coloured as the log it holds", &|| {
        foregrounds(&row_label(&root, 1).unwrap())
            .iter()
            .any(|(.., colour)| *colour == syntax_colour(TokenKind::Removed))
    });
    let list = syntax_list(&root);
    assert_eq!(
        list.selected_item()
            .and_downcast::<gtk::StringObject>()
            .unwrap()
            .string(),
        "Auto-detect (Log file)"
    );
    assert_eq!(temporaries(), before + 1);

    // Hex and the details are those of the file.
    h.press(&["2"]);
    h.wait("the bytes of the file", &|| {
        hex_text(&root).contains("1F 8B 08")
    });
    h.press(&["4"]);
    wait_status(&h, "Metadata");
    h.press(&["1"]);
    h.wait("the text again", &|| {
        shown_line(&root, 1).contains("request 1 ")
    });
    // The search is in the text.
    let search = h.search_entry();
    search.set_text("request 150 ");
    search.emit_activate();
    wait_status(&h, "line 150");
    h.press(&["Escape", "Escape"]);
    h.assert_closed("closed");
    h.wait("the copy is removed", &|| temporaries() == before);

    h.open("big.log.gz");
    wait_status(&h, "(unpacked, first 19.5 KiB only)");
    h.press(&["Escape"]);
    h.assert_closed("closed");

    h.open("cut.log.gz");
    wait_status(&h, "(damaged, unpacked only in part: ");
    let root = viewer_root(&h);
    h.wait("what could be read", &|| {
        shown_line(&root, 1).contains("request 1 ")
    });
    h.press(&["Escape"]);
    h.assert_closed("closed");

    h.open("bad.log.gz");
    wait_status(&h, "bad.log.gz (cannot unpack: ");
    h.press(&["Escape"]);
    h.assert_closed("closed");

    // A decoder that would need too much memory is not started; the details
    // of the file are still there.
    h.open("dict.log.xz");
    wait_status(
        &h,
        "dict.log.xz (cannot unpack: needs too much memory to show)",
    );
    h.press(&["4"]);
    wait_status(&h, "Metadata");
    h.press(&["Escape"]);
    h.assert_closed("closed");

    h.open("logs.tar.gz");
    wait_status(&h, "logs.tar.gz");
    let root = viewer_root(&h);
    Harness::pump(Duration::from_millis(600));
    assert!(!status(&h).contains("unpacked"), "{}", status(&h));
    assert!(shown_line(&root, 1).find("request").is_none() || hex_text(&root).contains("1F 8B"));
    assert_eq!(temporaries(), before);
    h.window.close();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn quick_view_shows_the_text_of_a_compressed_log() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("gzquick", ViewerOpenIn::WindowOverlay, &compressed_logs);
    let before = temporaries();
    h.select("app.log.1.gz");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    h.wait("the text inside", &|| {
        shown_line(&quick_view_root(&h), 1).contains("request 1 ")
    });
    assert_eq!(temporaries(), before + 1);
    // The cursor moves on: the copy goes.
    h.select("a.txt");
    h.wait("the next file", &|| {
        shown_line(&quick_view_root(&h), 1) == "line needle"
    });
    h.wait("the copy is removed", &|| temporaries() == before);
    h.window.close();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_message_of_outlook_shows_its_header_and_text() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(
        "outlookview",
        ViewerOpenIn::SeparateWindow,
        &|work, store| {
            std::fs::write(work.join("offer.msg"), outlook_builder::message().file()).unwrap();
            std::fs::write(work.join("text.msg"), b"only text\n").unwrap();
            let word = outlook_builder::Node::Stream("WordDocument".into(), vec![1; 5000]);
            std::fs::write(
                work.join("word.msg"),
                outlook_builder::compound(&[word], 512),
            )
            .unwrap();
            let long = outlook_builder::Mapi::default().text(0x1000, &"line\r\n".repeat(5000));
            std::fs::write(work.join("long.msg"), long.file()).unwrap();
            store.set("archives.max_preview_bytes", 20_000_u32).unwrap();
        },
    );
    let before = temporaries();
    h.open("offer.msg");
    let root = viewer_root(&h);
    h.wait("the header", &|| {
        shown_line(&root, 1) == "From: Ann <ann@example.org>"
    });
    assert_eq!(shown_line(&root, 3), "Subject: Grüße");
    assert_eq!(shown_line(&root, 6), "Zażółć");
    wait_status(&h, "offer.msg (text of the message)");
    // Hex is that of the file.
    h.press(&["2"]);
    h.wait("the bytes of the file", &|| {
        hex_text(&root).contains("D0 CF 11 E0")
    });
    // The next file opens in the view used last.
    h.press(&["1"]);
    h.wait("the text again", &|| shown_line(&root, 6) == "Zażółć");
    h.press(&["Escape"]);
    h.assert_closed("closed");
    h.wait("the copy is removed", &|| temporaries() == before);

    h.open("long.msg");
    wait_status(&h, "(text of the message, first 19.5 KiB only)");
    h.press(&["Escape"]);
    h.assert_closed("closed");

    // Other files of that name are shown as ever.
    h.open("text.msg");
    let root = viewer_root(&h);
    h.wait("the text", &|| shown_line(&root, 1) == "only text");
    assert!(!status(&h).contains("message"), "{}", status(&h));
    h.press(&["Escape"]);
    h.assert_closed("closed");
    h.open("word.msg");
    let root = viewer_root(&h);
    h.wait("the bytes", &|| hex_text(&root).contains("D0 CF 11 E0"));
    h.press(&["Escape"]);
    h.assert_closed("closed");

    h.select("offer.msg");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    h.wait("the text in the Quick View", &|| {
        shown_line(&quick_view_root(&h), 6) == "Zażółć"
    });
    h.window.close();
}
