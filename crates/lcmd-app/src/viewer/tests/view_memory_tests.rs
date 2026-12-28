//! The view remembered for each file type, in the viewer and in Quick View.

use lcmd_core::{RememberedView, ViewPlace};

use super::*;

fn setup(work: &std::path::Path, _: &mut ConfigStore) {
    std::fs::write(work.join("m1.json"), "{\"first\":1}").unwrap();
    std::fs::write(work.join("m2.JSON"), "{\"second\":2}").unwrap();
    std::fs::write(work.join("Makefile"), "all:\n").unwrap();
    for name in ["p1.png", "p2.png", "r1.jpg"] {
        let kind = if name.ends_with("jpg") { "jpeg" } else { "png" };
        gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, true, 8, 8, 5)
            .unwrap()
            .add_alpha(false, 0, 0, 0)
            .unwrap()
            .savev(work.join(name), kind, &[])
            .unwrap_or_else(|_| {
                gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 8, 5)
                    .unwrap()
                    .savev(work.join(name), kind, &[])
                    .unwrap();
            });
    }
    std::fs::write(
        work.join("k.pem"),
        "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEIA==\n-----END PRIVATE KEY-----\n",
    )
    .unwrap();
    // Text under the name of a picture.
    std::fs::write(work.join("s.png"), "not a picture\n").unwrap();
    crate::tests::test_input::write_zip(&work.join("y.zip"), &[("inner.json", "{\"in\":0}")]);
}

/// The view whose button is pressed in `root`.
fn view(root: &gtk::Widget) -> &'static str {
    ["text", "formatted", "hex", "preview", "metadata"]
        .into_iter()
        .find(|name| mode_active(root, &format!("viewer-mode-{name}")))
        .unwrap_or("none")
}

fn viewer_shows(h: &Harness, name: &str, expected: &str) {
    h.wait(&format!("{name} shown as {expected}"), &|| {
        h.viewer_title().ends_with(name)
            && h.viewer_window()
                .and_then(|window| window.child())
                .is_some_and(|root| view(&root) == expected)
    });
    // It stays: nothing switches the view afterwards.
    Harness::pump(Duration::from_millis(300));
    assert_eq!(view(&viewer_root(h)), expected, "{name}");
}

fn close_viewer(h: &Harness) {
    h.press(&["Escape"]);
    h.assert_closed("viewer closed");
}

fn open_shows(h: &Harness, name: &str, expected: &str) {
    h.open(name);
    viewer_shows(h, name, expected);
}

fn stored(h: &Harness) -> lcmd_core::ViewMemoryConfig {
    h.window.config_snapshot().view_memory
}

/// What another start of the application would read.
fn on_disk(h: &Harness) -> lcmd_core::ViewMemoryConfig {
    let directory = h.work.parent().unwrap().join("config");
    ConfigStore::open(Some(&directory))
        .unwrap()
        .config()
        .view_memory
        .clone()
}

fn entries(list: &[(String, String)]) -> Vec<(&str, &str)> {
    list.iter()
        .map(|(key, view)| (key.as_str(), view.as_str()))
        .collect()
}

fn viewer_memory_scenario(id: &str, open_in: ViewerOpenIn) {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(id, open_in, &setup);
    open_shows(&h, "m1.json", "text");
    h.press(&["2"]);
    viewer_shows(&h, "m1.json", "hex");
    h.wait("written", &|| {
        entries(&on_disk(&h).viewer) == [("json", "hex")]
    });
    close_viewer(&h);
    // The extension counts, in any case.
    open_shows(&h, "m2.JSON", "hex");
    // The default view forgets the type.
    h.press(&["1"]);
    viewer_shows(&h, "m2.JSON", "text");
    assert!(stored(&h).is_empty(), "{:?}", stored(&h));
    // A button is a choice too.
    formatted_button(&viewer_root(&h)).emit_clicked();
    viewer_shows(&h, "m2.JSON", "formatted");
    close_viewer(&h);
    open_shows(&h, "m1.json", "formatted");

    // N and P show each type in its own view: a.txt is not shown formatted or
    // in another view picked for another type.
    close_viewer(&h);
    open_shows(&h, "p1.png", "preview");
    h.press(&["4"]);
    viewer_shows(&h, "p1.png", "metadata");
    h.press(&["n"]);
    viewer_shows(&h, "p2.png", "metadata");
    h.press(&["n"]);
    viewer_shows(&h, "r1.jpg", "preview");
    h.press(&["p"]);
    viewer_shows(&h, "p2.png", "metadata");
    close_viewer(&h);

    // A file without an extension is not remembered.
    open_shows(&h, "Makefile", "text");
    h.press(&["2"]);
    viewer_shows(&h, "Makefile", "hex");
    close_viewer(&h);
    open_shows(&h, "Makefile", "text");
    close_viewer(&h);
    assert_eq!(
        entries(&stored(&h).viewer),
        [("json", "formatted"), ("png", "metadata")],
        "the type used last comes last"
    );
    assert_eq!(entries(&stored(&h).quick_view), []);

    // A member of an archive follows its own extension.
    h.select("y.zip");
    h.window.activate_selected();
    h.wait("archive listed", &|| {
        h.window
            .panel(h.window.active())
            .entries()
            .iter()
            .any(|entry| entry.name == "inner.json")
    });
    open_shows(&h, "inner.json", "formatted");
    close_viewer(&h);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn separate_viewer_remembers_the_view_of_each_file_type() {
    viewer_memory_scenario("memorysep", ViewerOpenIn::SeparateWindow);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn inline_viewer_remembers_the_view_of_each_file_type() {
    viewer_memory_scenario("memoryinline", ViewerOpenIn::WindowOverlay);
}

/// Views remembered by an earlier run.
fn seeded(work: &std::path::Path, store: &mut ConfigStore) {
    setup(work, store);
    // Larger than the limit of syntax colours: no Formatted view.
    std::fs::write(
        work.join("z.json"),
        format!("[{}0]", "1234567,".repeat(200_000)),
    )
    .unwrap();
    store.set("viewer.highlight_limit_mib", 1).unwrap();
    let memory = &mut store.config_mut().view_memory;
    for (key, view) in [
        ("png", RememberedView::Preview),
        ("jpg", RememberedView::Hex),
        ("json", RememberedView::Formatted),
    ] {
        memory.choose(ViewPlace::Viewer, key, &view, false);
    }
    store.save().unwrap();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn viewer_uses_views_of_an_earlier_run_where_the_file_can_show_them() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("memoryfallback", ViewerOpenIn::SeparateWindow, &seeded);
    open_shows(&h, "r1.jpg", "hex");
    close_viewer(&h);
    open_shows(&h, "m1.json", "formatted");
    close_viewer(&h);
    // Text is no picture, a large file is not reformatted: the normal view,
    // and the entry stays.
    open_shows(&h, "s.png", "text");
    // Picking the picture view it cannot show is not remembered either.
    h.press(&["3"]);
    Harness::pump(Duration::from_millis(500));
    close_viewer(&h);
    open_shows(&h, "z.json", "text");
    close_viewer(&h);
    let memory = stored(&h);
    for entry in [("png", "preview"), ("json", "formatted"), ("jpg", "hex")] {
        assert!(entries(&memory.viewer).contains(&entry), "{memory:?}");
    }

    // Full screen shows pictures, whatever their type remembers, and its mode
    // keys change nothing.
    open_shows(&h, "p2.png", "preview");
    h.press(&["F11"]);
    Harness::pump(Duration::from_millis(500));
    h.press(&["n"]);
    h.wait("the next picture", &|| h.viewer_title().ends_with("r1.jpg"));
    Harness::pump(Duration::from_millis(500));
    h.press(&["2", "4"]);
    h.press(&["Escape"]);
    viewer_shows(&h, "r1.jpg", "preview");
    assert!(
        entries(&stored(&h).viewer).contains(&("jpg", "hex")),
        "{:?}",
        stored(&h)
    );
    close_viewer(&h);
    h.window.close();
}

fn quick_view_shows(h: &Harness, name: &str, expected: &str) {
    h.select(name);
    h.wait(&format!("{name} previewed as {expected}"), &|| {
        view(&quick_view_root(h)) == expected
    });
    Harness::pump(Duration::from_millis(600));
    assert_eq!(view(&quick_view_root(h)), expected, "{name}");
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn quick_view_remembers_its_own_views() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("memoryquick", ViewerOpenIn::WindowOverlay, &setup);
    // Chosen in the viewer: Quick View does not follow.
    open_shows(&h, "m1.json", "text");
    h.press(&["2"]);
    viewer_shows(&h, "m1.json", "hex");
    close_viewer(&h);
    h.select("m1.json");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    quick_view_shows(&h, "m1.json", "text");
    h.press(&["Tab", "4"]);
    h.wait("metadata in the preview", &|| {
        view(&quick_view_root(&h)) == "metadata"
    });
    h.press(&["Tab"]);
    quick_view_shows(&h, "Makefile", "text");
    quick_view_shows(&h, "m2.JSON", "metadata");
    assert_eq!(entries(&stored(&h).viewer), [("json", "hex")]);
    assert_eq!(entries(&stored(&h).quick_view), [("json", "metadata")]);
    // A remembered Text never shows the text of a key in the preview.
    h.window
        .config_store()
        .borrow_mut()
        .as_mut()
        .expect("store")
        .config_mut()
        .view_memory
        .choose(ViewPlace::QuickView, "pem", &RememberedView::Text, false);
    quick_view_shows(&h, "k.pem", "metadata");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    // And the other way round.
    open_shows(&h, "m1.json", "hex");
    close_viewer(&h);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn remembered_views_can_be_switched_off_and_forgotten() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("memoryoff", ViewerOpenIn::SeparateWindow, &seeded);
    let (close, root) = crate::settings::test_open_page(&h.window, "tool-windows");
    Harness::pump(Duration::from_millis(600));
    let switch = descendants(&root)
        .into_iter()
        .filter_map(|widget| widget.downcast::<libadwaita::SwitchRow>().ok())
        .find(|row| {
            use libadwaita::prelude::PreferencesRowExt;
            row.title() == "Remember the view for each file type"
        })
        .expect("the setting row");
    assert!(switch.is_active(), "on by default");
    switch.set_active(false);
    Harness::pump(Duration::from_millis(300));
    assert!(!h.window.config_snapshot().viewer.remember_view);
    close();
    Harness::pump(Duration::from_millis(300));

    // Off: neither used nor changed.
    let before = stored(&h);
    open_shows(&h, "r1.jpg", "preview");
    h.press(&["4"]);
    viewer_shows(&h, "r1.jpg", "metadata");
    close_viewer(&h);
    open_shows(&h, "m1.json", "text");
    close_viewer(&h);
    assert_eq!(stored(&h), before);

    let (close, root) = crate::settings::test_open_page(&h.window, "tool-windows");
    Harness::pump(Duration::from_millis(600));
    let forget = find_named(&root, "viewer-forget-views")
        .and_downcast::<gtk::Button>()
        .expect("the button");
    // Focused, the page scrolls to it.
    forget.grab_focus();
    Harness::pump(Duration::from_millis(600));
    screenshot("preferences-remember-view-light");
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("preferences-remember-view-dark");
    forget.emit_clicked();
    assert!(stored(&h).is_empty());
    assert!(on_disk(&h).is_empty());
    close();
    h.window.close();
}
