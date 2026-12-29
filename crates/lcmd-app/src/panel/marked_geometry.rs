use crate::tests::patience::PATIENCE;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use gtk::prelude::*;
use lcmd_core::{Attrs, Entry, EntryKind, Listing, Location, TabState};

use super::PanelView;

#[derive(Debug, PartialEq, Eq)]
struct Geometry {
    text: (i32, i32),
    horizontal: (i32, i32, i32, i32),
    vertical: (i32, i32, i32, i32),
    allocation: (i32, i32),
}

fn labels(
    widget: &gtk::Widget,
    marked: bool,
    found: &mut BTreeMap<String, (Geometry, gtk::gdk::RGBA)>,
) {
    if widget.has_css_class("entry-row") && widget.has_css_class("marked") == marked {
        collect_labels(widget, found);
        return;
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        child = current.next_sibling();
        labels(&current, marked, found);
    }
}

fn collect_labels(widget: &gtk::Widget, found: &mut BTreeMap<String, (Geometry, gtk::gdk::RGBA)>) {
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        let text = label.text().to_string();
        if !text.is_empty() && label.is_mapped() {
            found.insert(
                text,
                (
                    Geometry {
                        text: label.layout().pixel_size(),
                        horizontal: label.measure(gtk::Orientation::Horizontal, -1),
                        vertical: label.measure(gtk::Orientation::Vertical, -1),
                        allocation: (label.width(), label.height()),
                    },
                    label.color(),
                ),
            );
        }
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        child = current.next_sibling();
        collect_labels(&current, found);
    }
}

fn snapshot(
    panel: &PanelView,
    marked: bool,
    expected: usize,
) -> BTreeMap<String, (Geometry, gtk::gdk::RGBA)> {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    loop {
        while context.pending() {
            context.iteration(false);
        }
        let mut found = BTreeMap::new();
        labels(panel.upcast_ref(), marked, &mut found);
        if found.len() == expected
            && found
                .values()
                .all(|(geometry, _)| geometry.allocation.0 > 0)
        {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {expected} labels: {found:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

// Run in a dedicated process, e.g. with project-local directories prepared first:
// env -u WAYLAND_DISPLAY GDK_BACKEND=x11 XDG_CONFIG_HOME="$PWD/.test-isolation/config" \
//   XDG_CACHE_HOME="$PWD/.test-isolation/cache" XDG_DATA_HOME="$PWD/.test-isolation/data" \
//   XDG_RUNTIME_DIR="$PWD/.test-isolation/runtime" TMPDIR="$PWD/.test-isolation/tmp" \
//   xvfb-run -a cargo test -p lcmd-app --bin lcmd marked_text_keeps_geometry_in_every_view_mode \
//   -- --ignored --test-threads=1
#[test]
#[ignore = "requires an isolated display and a dedicated GTK thread"]
#[allow(deprecated)]
fn marked_text_keeps_geometry_in_every_view_mode() {
    gtk::init().unwrap();
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    // The mark colour is a state rule, which the app keeps in `state.css`.
    for sheet in ["style.css", "state.css"] {
        let provider = gtk::CssProvider::new();
        provider.load_from_resource(&format!("/io/github/mrgryzon/lcmd/{sheet}"));
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    let location = Location::local("geometry-test");
    let entry = Arc::new(Entry {
        location: Location::local("geometry-test/Geometry-sample.txt"),
        name: "Geometry-sample.txt".into(),
        kind: EntryKind::File,
        size: Some(1234),
        modified: Some(UNIX_EPOCH + Duration::from_secs(1_600_000_000)),
        created: None,
        attrs: Attrs {
            unix_mode: Some(0o644),
            ..Attrs::default()
        },
        content_type: None,
        extra: lcmd_core::Properties::default(),
    });
    let mut tab = TabState::new(location.clone(), 1);
    tab.listing = Arc::new(Listing {
        location,
        entries: vec![entry.clone()],
        generation: 1,
        complete: true,
    });
    let panel: PanelView = glib::Object::new();
    panel.set_tab_content(1);
    let window = gtk::Window::builder()
        .default_width(1000)
        .default_height(700)
        .child(&panel)
        .build();
    window.present();

    // The Ext column is measured too, so Full runs in "separate" mode (five
    // labels); the default "in_name" Full view has four (no Ext column).
    for (mode, separate, count) in [
        ("full", true, 5),
        ("brief", true, 1),
        ("thumbnails", true, 1),
        ("full", false, 4),
    ] {
        crate::panel::set_extension_display(if separate {
            lcmd_core::ExtensionDisplay::Separate
        } else {
            lcmd_core::ExtensionDisplay::InName
        });
        tab.marks.set(entry.key(), false);
        panel.configure_mode(mode, None);
        panel.refresh_extension_column();
        panel.render(&tab);
        let before = snapshot(&panel, false, count);
        tab.marks.set(entry.key(), true);
        panel.render(&tab);
        let after = snapshot(&panel, true, count);
        let accent = panel.style_context().lookup_color("accent_color").unwrap();
        for (text, (geometry, color)) in &before {
            let (marked_geometry, marked_color) = after.get(text).unwrap();
            assert_eq!(
                geometry, marked_geometry,
                "{mode}: geometry changed for {text}"
            );
            assert_eq!(
                *marked_color, accent,
                "{mode}: mark color changed for {text}"
            );
            assert_ne!(
                *color, *marked_color,
                "{mode}: mark color was not applied for {text}"
            );
        }
    }
    window.close();
}
