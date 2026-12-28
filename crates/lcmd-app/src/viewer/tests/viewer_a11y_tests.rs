//! What the viewer says to a screen reader (Q621-7).

use super::*;

/// What was said since the last call.
fn said() -> Vec<String> {
    crate::a11y::take_announcements()
}

/// Waits for the next announcement and returns all there is once no other
/// follows.
fn next(h: &Harness, what: &str) -> Vec<String> {
    let collected = RefCell::new(said());
    h.wait(what, &|| {
        collected.borrow_mut().extend(said());
        !collected.borrow().is_empty()
    });
    Harness::pump(Duration::from_millis(600));
    let mut collected = collected.into_inner();
    collected.extend(said());
    collected
}

fn silent(what: &str) {
    Harness::pump(Duration::from_millis(900));
    assert_eq!(said(), Vec::<String>::new(), "{what}");
}

/// Presses `keys` and returns the one thing said for them.
fn press(h: &Harness, keys: &[&str]) -> String {
    said();
    h.press(keys);
    let mut heard = next(h, &format!("an announcement after {keys:?}"));
    assert_eq!(heard.len(), 1, "{keys:?}: {heard:?}");
    heard.remove(0)
}

/// Escape until the viewer is gone (a search entry takes the first ones).
fn close(h: &Harness) {
    for _ in 0..3 {
        if h.viewer_window().is_some() {
            h.press(&["Escape"]);
        }
    }
    h.assert_closed("viewer closed");
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn viewer_says_the_line_it_shows() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("saylines", ViewerOpenIn::SeparateWindow, &|work, _| {
        std::fs::write(work.join("d.txt"), "one\ntwo\n\nfour needle\n").unwrap();
        std::fs::write(work.join("e.txt"), "").unwrap();
    });

    // A long file: the view scrolls and the top line is said.
    said();
    h.open("zbig.txt");
    assert_eq!(next(&h, "open"), ["zbig.txt: row 1"]);
    assert_eq!(press(&h, &["Down"]), "row 2");
    assert_eq!(press(&h, &["Up"]), "row 1");
    // Keys in a row are answered once, where they end.
    assert_eq!(press(&h, &["Down", "Down", "Down"]), "row 4");
    let page = press(&h, &["Page_Down"]);
    assert!(
        page.starts_with("Line ") && page.contains(": row "),
        "{page}"
    );
    let end = press(&h, &["End"]);
    let first: u64 = end
        .strip_prefix("Line ")
        .and_then(|rest| rest.split(':').next())
        .and_then(|number| number.parse().ok())
        .unwrap_or_else(|| panic!("{end}"));
    assert!(first > 19_900, "{end}");
    // At the end the view cannot move: Down goes through the lines shown.
    assert_eq!(press(&h, &["Down"]), format!("row {}", first + 1));
    assert_eq!(press(&h, &["Down"]), format!("row {}", first + 2));
    assert_eq!(press(&h, &["End"]), "Line 20000: row 20000");
    said();
    h.press(&["Down"]);
    silent("Down at the last line");
    assert_eq!(press(&h, &["Home"]), "Line 1: row 1");
    said();
    h.press(&["Up"]);
    silent("Up at the first line");
    // Sideways keys show the same lines.
    h.press(&["Right"]);
    silent("Right");
    close(&h);

    // A short file, which no key can scroll.
    said();
    h.open("d.txt");
    assert_eq!(next(&h, "open"), ["d.txt: one"]);
    assert_eq!(press(&h, &["Down"]), "two");
    assert_eq!(press(&h, &["Down"]), "Blank");
    assert_eq!(press(&h, &["Down"]), "four needle");
    assert_eq!(press(&h, &["Up"]), "Blank");
    assert_eq!(press(&h, &["Home"]), "Line 1: one");

    // Search: the line of the match, or that there is none.
    h.press(&["Control_L+f"]);
    h.wait("search entry focused", &|| {
        h.viewer_focus()
            .is_some_and(|focus| focus.ancestor(gtk::Entry::static_type()).is_some())
    });
    h.search_entry().set_text("needle");
    assert_eq!(press(&h, &["Return"]), "Line 4: four needle");
    // The only match again, after going round the file.
    assert_eq!(
        press(&h, &["F3"]),
        "Search continued from the top. Line 4: four needle"
    );
    h.search_entry().set_text("haystack");
    assert_eq!(press(&h, &["Return"]), "No match found");
    // Go to an offset.
    said();
    let offset = descendants(&viewer_root(&h))
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Popover>().ok())
        .flat_map(|popover| descendants(popover.upcast_ref()))
        .find_map(|widget| widget.downcast::<gtk::Entry>().ok())
        .expect("offset entry");
    offset.set_text("4");
    offset.emit_activate();
    assert_eq!(next(&h, "go to"), ["Line 2: two"]);
    close(&h);

    said();
    h.open("e.txt");
    assert_eq!(next(&h, "open"), ["e.txt: empty file"]);
    close(&h);
    h.window.close();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn viewer_says_hex_rows_and_the_formatted_text() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("sayhex", ViewerOpenIn::SeparateWindow, &|work, _| {
        std::fs::write(work.join("f.json"), "{\"name\":\"lcmd\",\"n\":1}").unwrap();
    });

    said();
    h.open("zbig.bin");
    let heard = next(&h, "open");
    assert_eq!(heard.len(), 1, "{heard:?}");
    assert!(
        heard[0].starts_with("zbig.bin: 0x0: "),
        "the first hex row: {heard:?}"
    );
    let second = press(&h, &["Down"]);
    assert!(second.starts_with("0x10: "), "{second}");
    close(&h);

    said();
    h.open("f.json");
    assert_eq!(next(&h, "open").len(), 1);
    said();
    h.viewer_widget("viewer-mode-formatted")
        .downcast::<gtk::ToggleButton>()
        .unwrap()
        .emit_clicked();
    assert_eq!(next(&h, "formatted"), ["Line 1: {"]);
    close(&h);
    h.window.close();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn quick_view_says_nothing_of_its_own() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::new("sayquick", ViewerOpenIn::WindowOverlay);
    said();
    h.select("c.txt");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    h.wait("quick view text", &|| {
        h.window
            .quick_view_state()
            .borrow()
            .as_ref()
            .is_some_and(|view| {
                descendants(&view.container_widget())
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
                    .any(|label| label.text() == "third" && label.is_mapped())
            })
    });
    Harness::pump(Duration::from_millis(900));
    let heard = said();
    assert!(
        !heard.iter().any(|text| text.contains("third")),
        "{heard:?}"
    );
    h.window.close();
}

/// The announcements reach the accessibility bus, where a screen reader
/// listens.
#[cfg(unix)]
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn atspi_viewer_announcements_reach_the_bus() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let session = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).unwrap();
    let address = session
        .call_sync(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            "org.a11y.Bus",
            "GetAddress",
            None,
            None,
            gio::DBusCallFlags::NONE,
            10_000,
            gio::Cancellable::NONE,
        )
        .expect("the accessibility bus (at-spi2-core)")
        .child_value(0)
        .get::<String>()
        .unwrap();
    let bus = gio::DBusConnection::for_address_sync(
        &address,
        gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
            | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
        None,
        gio::Cancellable::NONE,
    )
    .unwrap();
    // GTK says nothing to a bus on which nobody listens for it.
    bus.call_sync(
        Some("org.a11y.atspi.Registry"),
        "/org/a11y/atspi/registry",
        "org.a11y.atspi.Registry",
        "RegisterEvent",
        Some(&("object:announcement", Vec::<String>::new(), "").to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        10_000,
        gio::Cancellable::NONE,
    )
    .unwrap();
    let heard: Rc<RefCell<Vec<String>>> = Rc::default();
    let log = Rc::clone(&heard);
    let _subscription = bus.subscribe_to_signal(
        None,
        Some("org.a11y.atspi.Event.Object"),
        Some("Announcement"),
        None,
        None,
        gio::DBusSignalFlags::NONE,
        move |signal| {
            // (detail, priority, 0, text, properties)
            if let Some(text) = signal
                .parameters
                .child_value(3)
                .as_variant()
                .and_then(|value| value.get::<String>())
            {
                log.borrow_mut().push(text);
            }
        },
    );

    let h = Harness::new("saybus", ViewerOpenIn::SeparateWindow);
    let has = |text: &str| heard.borrow().iter().any(|said| said == text);
    h.open("zbig.txt");
    h.wait("the first line on the bus", &|| has("zbig.txt: row 1"));
    h.press(&["Down"]);
    h.wait("the next line on the bus", &|| has("row 2"));
    close(&h);
    h.window.close();
}
