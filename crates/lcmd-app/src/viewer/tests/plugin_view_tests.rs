//! The views of viewer plugins in the viewer, in Quick View and as thumbnails,
//! with the Python test viewer of `crates/lcmd-plugin`.

use crate::tests::patience::PATIENCE;
use lcmd_core::PluginsConfig;
use lcmd_core::plugins::{Origin, find_plugins, standard_folders};

use super::*;

const MANIFEST: &str = concat!(
    "id = \"test.viewer\"\nname = \"Test views\"\nversion = \"1.0\"\nprotocol = 1\n",
    "[program]\ninterpreter = \"python3\"\nfile = \"viewer_plugin.py\"\n",
    include_str!("../../../../lcmd-plugin/tests/support/viewers.toml"),
);

fn setup(work: &std::path::Path, store: &mut ConfigStore) {
    assert!(
        std::env::var_os("XDG_DATA_HOME").is_some(),
        "GUI tests run with their own data folder (tools/test-in-container.sh)"
    );
    let folder = standard_folders()
        .into_iter()
        .find(|folder| folder.origin == Origin::User)
        .unwrap()
        .path
        .join("test.viewer");
    std::fs::create_dir_all(&folder).unwrap();
    for (name, text) in [
        ("plugin.toml", MANIFEST),
        (
            "viewer_plugin.py",
            include_str!("../../../../lcmd-plugin/tests/python/viewer_plugin.py"),
        ),
        (
            "lcmd_plugin.py",
            include_str!("../../../../../plugins/python/lcmd_plugin.py"),
        ),
    ] {
        std::fs::write(folder.join(name), text).unwrap();
    }
    let mut plugins = PluginsConfig::default();
    plugins.turn_on(&find_plugins(&standard_folders())[0]);
    store.set("plugins.trusted", &plugins.trusted).unwrap();
    for (name, contents) in [
        ("helper.raw", "[40, 30]"),
        ("helper.s.raw", "[30, 50]"),
        ("helper.viewtext", "alpha beta gamma"),
        ("helper.viewtable", "alpha beta gamma"),
        ("helper.viewrows", "alpha beta"),
        ("helper.viewmarkdown", "A heading"),
        ("m.viewfail", ""),
        ("bad.raw", r#"{"then": "fail"}"#),
        ("slow.raw", r#"{"then": "wait"}"#),
    ] {
        std::fs::write(work.join(name), contents).unwrap();
    }
    crate::tests::test_input::write_zip(&work.join("y.zip"), &[("helper.raw", "[20, 10]")]);
}

fn status(h: &Harness) -> String {
    let root = viewer_root(h);
    descendants(&root)
        .into_iter()
        .filter(gtk::Widget::is_mapped)
        .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
        .map(|label| label.text().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn says(h: &Harness, text: &str) {
    h.wait(&format!("“{text}” on screen"), &|| {
        h.viewer_window().is_some() && status(h).contains(text)
    });
}

fn plugin_active(h: &Harness) -> bool {
    mode_active(&viewer_root(h), "viewer-mode-plugin-0")
}

fn close(h: &Harness) {
    h.press(&["Escape"]);
    h.assert_closed("viewer closed");
}

fn views_scenario(id: &str, open_in: ViewerOpenIn) {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup(id, open_in, &setup);

    // A picture is the view of its file, named by the plugin.
    h.open("helper.raw");
    says(&h, "Raw picture: 40 × 30");
    assert!(plugin_active(&h));
    screenshot(&format!("{id}-plugin-picture"));
    // Another view by its key, and remembered; then the plugin's again.
    h.press(&["1"]);
    h.wait("text", &|| {
        mode_active(&viewer_root(&h), "viewer-mode-text")
    });
    close(&h);
    h.open("helper.raw");
    h.wait("remembered", &|| {
        h.viewer_window().is_some() && mode_active(&viewer_root(&h), "viewer-mode-text")
    });
    h.press(&["5"]);
    says(&h, "Raw picture: 40 × 30");
    assert!(
        h.window.config_snapshot().view_memory.viewer.is_empty(),
        "the plugin's view is the normal one"
    );
    // The next file.
    h.press(&["n"]);
    says(&h, "Raw picture: 30 × 50");
    close(&h);

    h.open("helper.viewtext");
    says(&h, "Words, 3 lines");
    screenshot(&format!("{id}-plugin-text"));
    close(&h);
    h.open("helper.viewtable");
    says(&h, "Words, 3 rows");
    h.viewer_widget("viewer-plugin-table");
    screenshot(&format!("{id}-plugin-table"));
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot(&format!("{id}-plugin-table-dark"));
    libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::Default);
    close(&h);
    h.open("helper.viewrows");
    says(&h, "Words, 2 rows");
    close(&h);
    h.open("helper.viewmarkdown");
    says(&h, "helper.viewmarkdown — Words");
    screenshot(&format!("{id}-plugin-markdown"));
    close(&h);

    // Failures: the reason, and the file as lcmd shows it.
    h.open("bad.raw");
    says(&h, "Test views");
    h.wait("fallback", &|| {
        mode_active(&viewer_root(&h), "viewer-mode-text")
    });
    screenshot(&format!("{id}-plugin-failed"));
    close(&h);

    // A request that goes on ends with the next file and with the viewer.
    h.open("slow.raw");
    says(&h, "Loading Raw picture");
    h.press(&["1"]);
    h.wait("text", &|| {
        mode_active(&viewer_root(&h), "viewer-mode-text")
    });
    close(&h);
    // Text was chosen for this type: back to the plugin's view.
    h.open("helper.s.raw");
    h.wait("text", &|| {
        h.viewer_window().is_some() && mode_active(&viewer_root(&h), "viewer-mode-text")
    });
    h.press(&["5"]);
    says(&h, "Raw picture: 30 × 50");

    // Turned off: the views go, a remembered one falls back.
    close(&h);
    crate::plugins::apply(&PluginsConfig::default());
    h.open("helper.viewtext");
    h.wait("plain text", &|| {
        h.viewer_window().is_some() && mode_active(&viewer_root(&h), "viewer-mode-text")
    });
    Harness::pump(Duration::from_millis(300));
    assert!(!find_named(&viewer_root(&h), "viewer-mode-plugin-0").is_some_and(|b| b.is_visible()));
    close(&h);
    h.window.close();
}

/// Ctrl+A and Ctrl+C take the text and the whole table of a plugin.
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn plugin_text_and_tables_are_copied_whole() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("plugincopy", ViewerOpenIn::SeparateWindow, &setup);
    let copy = |h: &Harness| {
        h.window.clipboard().set_text("-");
        h.press(&["Control_L+a"]);
        h.press(&["Control_L+c"]);
        let deadline = Instant::now() + PATIENCE;
        loop {
            let found: Rc<RefCell<Option<String>>> = Rc::default();
            let slot = found.clone();
            h.window
                .clipboard()
                .read_text_async(gtk::gio::Cancellable::NONE, move |result| {
                    slot.replace(result.ok().flatten().map(Into::into));
                });
            h.wait("the clipboard", &|| found.borrow().is_some());
            let text = found.take().unwrap();
            if text != "-" {
                return text;
            }
            assert!(Instant::now() < deadline, "nothing was copied");
            Harness::pump(Duration::from_millis(50));
        }
    };
    for (name, loaded, words) in [
        ("helper.viewtext", "Words, 3 lines", "alpha beta gamma"),
        ("helper.viewtable", "Words, 3 rows", "alpha beta gamma"),
        (
            "helper.viewmarkdown",
            "helper.viewmarkdown — Words",
            "A heading",
        ),
    ] {
        h.open(name);
        says(&h, loaded);
        let text = copy(&h);
        for word in words.split(' ') {
            assert!(text.contains(word), "{name}: {text:?}");
        }
        println!("{name}: {text:?}");
        close(&h);
    }
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn separate_viewer_shows_the_views_of_plugins() {
    views_scenario("pluginviewsep", ViewerOpenIn::SeparateWindow);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn inline_viewer_shows_the_views_of_plugins() {
    views_scenario("pluginviewinline", ViewerOpenIn::WindowOverlay);
}

/// How many tiles of the active panel show a texture.
fn thumbnails(h: &Harness) -> usize {
    descendants(h.window.panel(h.window.active()).grid().upcast_ref())
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Image>().ok())
        .filter(|image| {
            image
                .paintable()
                .is_some_and(|paintable| paintable.is::<gtk::gdk::Texture>())
        })
        .count()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn quick_view_and_thumbnails_show_plugin_pictures() {
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("pluginviewquick", ViewerOpenIn::WindowOverlay, &setup);
    h.select("helper.viewtable");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);
    let preview = |text: &str| {
        h.wait(&format!("“{text}” in Quick View"), &|| {
            descendants(&quick_view_root(&h))
                .into_iter()
                .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
                .any(|label| label.text().contains(text))
        });
    };
    preview("Words, 3 rows");
    h.select("helper.raw");
    preview("Raw picture: 40 × 30");
    screenshot("plugin-quick-view");
    h.window.set_default_size(640, 600);
    Harness::pump(Duration::from_millis(600));
    screenshot("plugin-quick-view-narrow");
    h.window.set_default_size(1100, 760);
    Harness::pump(Duration::from_millis(600));
    // Moving on quickly: only the last file counts.
    for name in ["slow.raw", "helper.viewtext", "slow.raw", "helper.s.raw"] {
        h.select(name);
        Harness::pump(Duration::from_millis(150));
    }
    preview("Raw picture: 30 × 50");
    crate::viewer::viewer_integration::toggle_quick_view(&h.window);

    // helper.raw and helper.s.raw have thumbnails; bad.raw and slow.raw do not,
    // and do not keep the others waiting.
    h.window
        .dispatch(lcmd_core::Msg::SetViewMode("thumbnails".into()));
    h.wait("thumbnails", &|| thumbnails(&h) == 2);
    screenshot("plugin-thumbnails");

    // A member of an archive.
    h.select("y.zip");
    h.window.activate_selected();
    h.wait("the member's thumbnail", &|| thumbnails(&h) == 1);
    h.open("helper.raw");
    says(&h, "Raw picture: 20 × 10");
    close(&h);
    h.window.close();
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn plugin_tables_are_selected_by_dragging() {
    use super::select_tests::{copy, drag, label_in, open_inline_with, point};
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let h = Harness::with_setup("plugindrag", ViewerOpenIn::WindowOverlay, &setup);
    open_inline_with(&h, "helper.viewtable");
    says(&h, "Words, 3 rows");
    let root = || super::copy_tests::root(&h);
    let first = label_in(&h, &root, 0, 0);
    let third = label_in(&h, &root, 2, 0);
    drag(&h, point(&h, &first, 0), point(&h, &third, 2));
    let text = copy(&h);
    assert_eq!(text.lines().count(), 3, "{text:?}");
    assert!(
        text.starts_with("alpha") || text.contains("\talpha"),
        "{text:?}"
    );
}
