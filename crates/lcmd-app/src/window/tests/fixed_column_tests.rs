use super::*;
use crate::panel::EntryObject;
use crate::tests::patience::PATIENCE;
use std::time::Instant;

fn pump(duration: Duration) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn pump_until(what: &str, predicate: &dyn Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !predicate() && Instant::now() < deadline {
        pump(Duration::from_millis(20));
    }
    assert!(predicate(), "timed out waiting for {what}");
}

fn collect(widget: &gtk::Widget, css_name: &str, out: &mut Vec<gtk::Widget>) {
    let mut child = widget.first_child();
    while let Some(current) = child {
        if current.css_name() == css_name && current.is_mapped() {
            out.push(current.clone());
        }
        collect(&current, css_name, out);
        child = current.next_sibling();
    }
}

/// (x, width) of each visible column header of the Full view, in view order.
fn header_geometry(panel: &PanelView) -> Vec<(i32, i32)> {
    let view = panel.view();
    let mut headers = Vec::new();
    let header = view
        .first_child()
        .filter(|widget| widget.css_name() == "header")
        .expect("column header row");
    let mut child = header.first_child();
    while let Some(button) = child {
        if button.is_mapped() && button.width() > 0 {
            #[allow(clippy::cast_possible_truncation)]
            let x = button
                .compute_point(&view, &gtk::graphene::Point::new(0.0, 0.0))
                .map_or(0, |point| point.x().round() as i32);
            headers.push((x, button.width()));
        }
        child = button.next_sibling();
    }
    headers
}

/// Width of each Brief/Thumbnails cell.
fn grid_cell_widths(panel: &PanelView) -> Vec<i32> {
    let mut cells = Vec::new();
    collect(panel.grid().upcast_ref(), "child", &mut cells);
    cells.iter().map(gtk::Widget::width).collect()
}

fn size_texts(panel: &PanelView) -> Vec<String> {
    let model = panel.selection();
    (0..model.n_items())
        .filter_map(|index| model.item(index).and_downcast::<EntryObject>())
        .map(|entry| entry.property::<String>("size"))
        .collect()
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn column_widths_do_not_depend_on_the_listing() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
    gtk::style_context_add_provider_for_display(
        &gtk::gdk::Display::default().unwrap(),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.fixedcolumnstest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::current_dir()
        .unwrap()
        .join(format!("target/fixed-columns-test-{}", std::process::id()));
    let listing = directory.join("listing");
    std::fs::create_dir_all(&listing).unwrap();
    std::fs::write(listing.join("a.txt"), "12345").unwrap();
    std::fs::write(listing.join("b.rs"), "x").unwrap();
    std::fs::create_dir_all(listing.join("sub")).unwrap();
    let store = lcmd_core::ConfigStore::open(Some(&directory)).unwrap();
    let mut config = store.config().clone();
    config.general.extension_display = lcmd_core::ExtensionDisplay::Separate;
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&listing), Location::local(&listing)),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1400, 700);
    window.present();
    let panel = window.panel(Side::Left);
    pump_until("listing", &|| {
        !window.is_loading() && size_texts(panel).iter().any(|text| text == "5 B")
    });
    pump(Duration::from_millis(400));

    // Full view: record, change the listing, compare.
    let before = header_geometry(panel);
    let panel_width = panel.width();
    assert_eq!(before.len(), 5, "five column headers: {before:?}");
    let (name_before, rest_before) = (before[0], before[1..].to_vec());
    for (_, width) in &rest_before {
        assert!(*width > 40, "fixed columns have real widths: {before:?}");
    }
    // The widest content must fit without ellipsis.
    let widest_size = size_texts(panel);
    assert_ne!(widest_size.len(), 0);

    let big = std::fs::File::create(listing.join("big.bin")).unwrap();
    big.set_len(1_288_490_189).unwrap(); // 1.20 GiB
    std::fs::write(listing.join("a.txt"), vec![0u8; 1023 * 1024 + 500]).unwrap();
    std::fs::write(
        listing.join("a-much-longer-file-name-than-any-other.extension"),
        "z",
    )
    .unwrap();
    window.dispatch(Msg::Refresh);
    pump_until("grown listing", &|| {
        let texts = size_texts(panel);
        texts.iter().any(|text| text == "1.20 GiB")
            && texts.iter().any(|text| text.ends_with("KiB"))
    });
    pump(Duration::from_millis(400));
    assert_eq!(panel.width(), panel_width);
    let after = header_geometry(panel);
    assert_eq!(
        after, before,
        "column geometry must not follow the contents"
    );

    // Cells do not ellipsize the widest strings.
    let mut labels = Vec::new();
    collect(panel.view().upcast_ref(), "label", &mut labels);
    for label in labels {
        let label = label.downcast::<gtk::Label>().unwrap();
        let text = label.text();
        if text.ends_with("GiB") || text.ends_with("KiB") || text.contains(':') {
            assert!(
                !label.layout().is_ellipsized(),
                "'{text}' is ellipsized in a fixed column"
            );
        }
    }

    // Only a change of the panel width moves widths, and only the Name column's.
    window.set_default_size(1250, 700);
    pump_until("narrower panel", &|| panel.width() < panel_width);
    pump(Duration::from_millis(400));
    let narrow = header_geometry(panel);
    assert_eq!(narrow.len(), 5);
    assert!(narrow[0].1 < name_before.1, "Name shrinks: {narrow:?}");
    let narrow_rest: Vec<i32> = narrow[1..].iter().map(|(_, width)| *width).collect();
    let rest_widths: Vec<i32> = rest_before.iter().map(|(_, width)| *width).collect();
    assert_eq!(narrow_rest, rest_widths, "fixed columns keep their width");
    window.set_default_size(1400, 700);
    pump_until("restored panel width", &|| panel.width() == panel_width);
    pump(Duration::from_millis(400));
    assert_eq!(header_geometry(panel), before);

    // Compact layout density recomputes, but to the same pure function.
    window
        .save_config_setting("appearance.layout_density", &"compact")
        .unwrap();
    pump(Duration::from_millis(400));
    let compact = header_geometry(panel);
    assert_eq!(
        compact.iter().map(|(_, w)| *w).collect::<Vec<_>>(),
        before.iter().map(|(_, w)| *w).collect::<Vec<_>>()
    );
    window
        .save_config_setting("appearance.layout_density", &"regular")
        .unwrap();
    pump(Duration::from_millis(300));

    // Brief view: cell widths are a function of the view width.
    window.dispatch(Msg::SetViewMode("brief".into()));
    pump_until("brief view", &|| panel.is_brief());
    pump(Duration::from_millis(500));
    let brief_before = grid_cell_widths(panel);
    assert!(brief_before.len() > 1, "{brief_before:?}");
    std::fs::write(
        listing.join("an-even-longer-name-for-the-brief-view-grid-cells-to-measure.txt"),
        "z",
    )
    .unwrap();
    window.dispatch(Msg::Refresh);
    pump_until("new brief entry", &|| {
        (0..panel.selection().n_items()).any(|index| {
            panel
                .selection()
                .item(index)
                .and_downcast::<EntryObject>()
                .is_some_and(|entry| entry.name().starts_with("an-even-longer"))
        })
    });
    pump(Duration::from_millis(500));
    let brief_after = grid_cell_widths(panel);
    assert_eq!(
        brief_after
            .iter()
            .collect::<std::collections::BTreeSet<_>>(),
        brief_before
            .iter()
            .collect::<std::collections::BTreeSet<_>>(),
        "brief cell widths must not follow the contents"
    );
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

/// Text of the visible date cells (labels shaped like a date) of the Full view.
fn visible_labels(panel: &PanelView) -> Vec<String> {
    let mut labels = Vec::new();
    collect(panel.view().upcast_ref(), "label", &mut labels);
    labels
        .into_iter()
        .filter_map(|label| label.downcast::<gtk::Label>().ok())
        .map(|label| label.text().to_string())
        .collect()
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn date_format_setting_updates_rows_and_column_width_live() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
    gtk::style_context_add_provider_for_display(
        &gtk::gdk::Display::default().unwrap(),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.dateformattest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::current_dir()
        .unwrap()
        .join(format!("target/date-format-test-{}", std::process::id()));
    let listing = directory.join("listing");
    std::fs::create_dir_all(&listing).unwrap();
    let file = std::fs::File::create(listing.join("a.txt")).unwrap();
    // 2023-11-14 (UTC), so the year is the same in every time zone.
    file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        .unwrap();
    drop(file);
    let store = lcmd_core::ConfigStore::open(Some(&directory)).unwrap();
    let mut config = store.config().clone();
    config.general.extension_display = lcmd_core::ExtensionDisplay::Separate;
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&listing), Location::local(&listing)),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1400, 700);
    window.present();
    let panel = window.panel(Side::Left);
    pump_until("listing", &|| {
        !window.is_loading()
            && visible_labels(panel)
                .iter()
                .any(|text| text.starts_with("2023-11-1"))
    });
    pump(Duration::from_millis(400));
    let date_width = |panel: &PanelView| header_geometry(panel)[3].1;
    let default_width = date_width(panel);

    // A short format: the cells change and the column shrinks, with no relisting.
    let generation = window
        .controller()
        .store
        .borrow()
        .state()
        .panel(Side::Left)
        .active_tab()
        .listing
        .generation;
    window
        .save_config_setting("general.date_format", &"%Y")
        .unwrap();
    pump_until("short format", &|| {
        visible_labels(panel).iter().any(|text| text == "2023")
    });
    pump(Duration::from_millis(400));
    let short_width = date_width(panel);
    assert!(
        short_width < default_width,
        "{short_width} < {default_width}"
    );
    assert_eq!(
        window
            .controller()
            .store
            .borrow()
            .state()
            .panel(Side::Left)
            .active_tab()
            .listing
            .generation,
        generation,
        "changing the format must not list the directory again"
    );

    // A long format with names: the column grows to fit the longest names.
    window
        .save_config_setting("general.date_format", &"%A, %d %B %Y %H:%M:%S")
        .unwrap();
    pump_until("long format", &|| {
        visible_labels(panel)
            .iter()
            .any(|text| text.contains("2023") && text.contains(", "))
    });
    pump(Duration::from_millis(400));
    let long_width = date_width(panel);
    assert!(long_width > default_width, "{long_width} > {default_width}");
    let mut labels = Vec::new();
    collect(panel.view().upcast_ref(), "label", &mut labels);
    for label in labels {
        let label = label.downcast::<gtk::Label>().unwrap();
        if label.text().contains(", ") {
            assert!(
                !label.layout().is_ellipsized(),
                "'{}' ellipsized",
                label.text()
            );
        }
    }

    // An invalid format in the config falls back to the default.
    window
        .save_config_setting("general.date_format", &"%Q")
        .unwrap();
    pump_until("fallback", &|| {
        visible_labels(panel)
            .iter()
            .any(|text| text.starts_with("2023-11-1"))
    });
    pump(Duration::from_millis(400));
    assert_eq!(date_width(panel), default_width);
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn extension_display_setting_switches_name_and_ext_live() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
    gtk::style_context_add_provider_for_display(
        &gtk::gdk::Display::default().unwrap(),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.extinnametest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::current_dir()
        .unwrap()
        .join(format!("target/ext-in-name-test-{}", std::process::id()));
    let listing = directory.join("listing");
    std::fs::create_dir_all(&listing).unwrap();
    std::fs::write(listing.join("report.tar.gz"), "12345").unwrap();
    let store = lcmd_core::ConfigStore::open(Some(&directory)).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&listing), Location::local(&listing)),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1400, 700);
    window.present();
    let panel = window.panel(Side::Left);
    let has = |text: &str| visible_labels(panel).iter().any(|label| label == text);
    pump_until("listing", &|| !window.is_loading() && has("report.tar.gz"));
    pump(Duration::from_millis(400));
    let generation = || {
        window
            .controller()
            .store
            .borrow()
            .state()
            .panel(Side::Left)
            .active_tab()
            .listing
            .generation
    };
    let listed = generation();

    // Default "in_name": the whole name in Name, no Ext column.
    assert!(has("report.tar.gz") && !has("gz") && !has("Ext"));
    let in_name = header_geometry(panel);
    assert_eq!(in_name.len(), 4, "{in_name:?}");

    // "separate": Name without the extension, Ext column with it; Name gives its room up
    // while the fixed columns keep their widths.
    window
        .save_config_setting("general.extension_display", &"separate")
        .unwrap();
    pump(Duration::from_millis(400));
    assert!(has("report.tar") && has("gz") && has("Ext") && !has("report.tar.gz"));
    let separate = header_geometry(panel);
    assert_eq!(separate.len(), 5, "{separate:?}");
    for (shown, before) in separate[2..].iter().zip(&in_name[1..]) {
        assert_eq!(
            shown.1, before.1,
            "fixed widths: {separate:?} vs {in_name:?}"
        );
    }
    assert!(
        (separate[1].0 + separate[1].1 - in_name[0].0 - in_name[0].1).abs() <= 2,
        "Name and Ext together fill the old Name: {separate:?} vs {in_name:?}"
    );
    assert_eq!(generation(), listed, "no relisting");

    // F2 edits the real full name, whatever Name shows.
    assert!(panel.begin_rename());
    pump(Duration::from_millis(300));
    let mut editors = Vec::new();
    collect(panel.view().upcast_ref(), "entry", &mut editors);
    let editor = editors
        .pop()
        .and_downcast::<gtk::Entry>()
        .expect("inline editor");
    assert_eq!(editor.text(), "report.tar.gz");
    assert_eq!(editor.selection_bounds(), Some((0, 10)));
    if let Some(stack) = editor.parent().and_downcast::<gtk::Stack>() {
        stack.set_visible_child_name("display");
    }
    pump(Duration::from_millis(200));
    assert!(has("report.tar"), "label unchanged after the editor closes");

    // Back to "in_name": the original layout returns.
    window
        .save_config_setting("general.extension_display", &"in_name")
        .unwrap();
    pump(Duration::from_millis(400));
    assert!(has("report.tar.gz") && !has("gz") && !has("Ext"));
    assert_eq!(header_geometry(panel), in_name);
    assert_eq!(generation(), listed, "no relisting");

    // "separate" with Ext hidden by the view mode: Name keeps the whole name.
    let mut mode = lcmd_core::ViewModeConfig::default();
    for column in &mut mode.columns {
        column.visible = column.id != "ext";
    }
    window
        .save_config_setting("general.extension_display", &"separate")
        .unwrap();
    pump(Duration::from_millis(300));
    panel.configure_columns(&lcmd_core::ViewModeDef::from(&mode));
    pump(Duration::from_millis(400));
    assert!(has("report.tar.gz") && !has("Ext"));
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn file_list_font_applies_live_and_resizes_columns() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
    gtk::style_context_add_provider_for_display(
        &gtk::gdk::Display::default().unwrap(),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.fonttest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::current_dir()
        .unwrap()
        .join(format!("target/font-test-{}", std::process::id()));
    let listing = directory.join("listing");
    std::fs::create_dir_all(&listing).unwrap();
    let file = std::fs::File::create(listing.join("a.txt")).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        .unwrap();
    drop(file);
    std::fs::write(listing.join("Readme.md"), "hello world").unwrap();
    std::fs::write(listing.join("main.rs"), "fn main() {}").unwrap();
    std::fs::create_dir_all(listing.join("Documents")).unwrap();
    let store = lcmd_core::ConfigStore::open(Some(&directory)).unwrap();
    let mut config = store.config().clone();
    // Keep the Ext column (the default shows names whole and hides it).
    config.general.extension_display = lcmd_core::ExtensionDisplay::Separate;
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&listing), Location::local(&listing)),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1400, 700);
    window.present();
    // One panel: room for every column at the large font too.
    gio::prelude::ActionGroupExt::activate_action(&window, "show-only-left", None);
    let panel = window.panel(Side::Left);
    pump_until("listing", &|| {
        !window.is_loading()
            && visible_labels(panel)
                .iter()
                .any(|text| text.starts_with("2023-11-1"))
    });
    pump(Duration::from_millis(400));
    let widths = |panel: &PanelView| -> Vec<i32> {
        header_geometry(panel).iter().map(|(_, w)| *w).collect()
    };
    // The date label of the first row: (family, size in points).
    let date_font = |panel: &PanelView| -> (String, f64) {
        let mut labels = Vec::new();
        collect(panel.view().upcast_ref(), "label", &mut labels);
        let label = labels
            .into_iter()
            .filter_map(|label| label.downcast::<gtk::Label>().ok())
            .find(|label| label.text().starts_with("2023-11-1"))
            .expect("date label");
        let description = label.pango_context().font_description().expect("font");
        // CSS sizes arrive as absolute (device unit) sizes; 96 dpi here.
        let mut size = f64::from(description.size()) / f64::from(gtk::pango::SCALE);
        if description.is_size_absolute() {
            size *= 72.0 / 96.0;
        }
        (description.family().unwrap_or_default().to_string(), size)
    };
    let shot = |name: &str| {
        if let Some(dir) = std::env::var_os("LCMD_FONT_SCREENSHOT_DIR") {
            pump(Duration::from_millis(400));
            assert!(
                std::process::Command::new("import")
                    .args(["-window", "root"])
                    .arg(std::path::Path::new(&dir).join(name))
                    .status()
                    .expect("screenshot requires ImageMagick import")
                    .success()
            );
        }
    };
    let original = widths(panel);
    let (original_family, original_size) = date_font(panel);
    assert!(
        !original_family.contains("Mono"),
        "default font is not monospace: {original_family}"
    );

    window
        .save_config_setting(
            "appearance.fonts.file_list",
            &lcmd_core::fonts::FontSpec::new("DejaVu Sans Mono", Some(18.0)),
        )
        .unwrap();
    pump(Duration::from_millis(600));
    let (family, size) = date_font(panel);
    assert!(family.contains("DejaVu Sans Mono"), "{family}");
    assert!((size - 18.0).abs() < 1.0, "{size}");
    shot("file-list-mono.png");
    let large = widths(panel);
    assert!(
        large[3] > original[3] && large[2] > original[2],
        "fixed columns follow the font: {large:?} vs {original:?}"
    );
    // Rows are tall enough for the larger text.
    let mut labels = Vec::new();
    collect(panel.view().upcast_ref(), "label", &mut labels);
    for label in labels {
        let label = label.downcast::<gtk::Label>().unwrap();
        if label.text().starts_with("2023-11-1") {
            assert!(!label.layout().is_ellipsized());
            let row = label.parent().expect("row");
            assert!(row.height() >= label.height(), "row clips its text");
        }
    }

    window
        .save_config_setting(
            "appearance.fonts.file_list",
            &lcmd_core::fonts::FontSpec::new("DejaVu Serif", Some(14.0)),
        )
        .unwrap();
    pump(Duration::from_millis(600));
    assert!(date_font(panel).0.contains("DejaVu Serif"));
    shot("file-list-serif.png");

    window
        .save_config_setting(
            "appearance.fonts.file_list",
            &lcmd_core::fonts::FontSpec::default(),
        )
        .unwrap();
    pump(Duration::from_millis(600));
    assert_eq!(widths(panel), original);
    let (family, size) = date_font(panel);
    assert_eq!(family, original_family);
    assert!((size - original_size).abs() < 0.01);
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}

/// Family and size in points of the font `widget` is drawn with.
fn font_of(widget: &impl IsA<gtk::Widget>) -> (String, f64) {
    let description = widget.pango_context().font_description().expect("font");
    let mut size = f64::from(description.size()) / f64::from(gtk::pango::SCALE);
    if description.is_size_absolute() {
        size *= 72.0 / 96.0;
    }
    (description.family().unwrap_or_default().to_string(), size)
}

#[test]
#[cfg(embedded_terminal)]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn viewer_terminal_and_interface_fonts_apply_live() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
    gtk::style_context_add_provider_for_display(
        &gtk::gdk::Display::default().unwrap(),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.otherfontstest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let directory = std::env::current_dir()
        .unwrap()
        .join(format!("target/other-fonts-test-{}", std::process::id()));
    let listing = directory.join("listing");
    std::fs::create_dir_all(&listing).unwrap();
    std::fs::write(listing.join("a.txt"), "first line\nsecond line\n").unwrap();
    let store = lcmd_core::ConfigStore::open(Some(&directory)).unwrap();
    let mut config = store.config().clone();
    config.appearance.show_command_line = true;
    let window = LcmdWindow::new(
        &application,
        AppState::new(Location::local(&listing), Location::local(&listing)),
        WindowOptions {
            show_parent: false,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.set_default_size(1400, 700);
    window.present();
    pump(Duration::from_millis(500));
    let shot = |name: &str| {
        if let Some(dir) = std::env::var_os("LCMD_FONT_SCREENSHOT_DIR") {
            pump(Duration::from_millis(500));
            assert!(
                std::process::Command::new("import")
                    .args(["-window", "root"])
                    .arg(std::path::Path::new(&dir).join(name))
                    .status()
                    .expect("screenshot requires ImageMagick import")
                    .success()
            );
        }
    };
    let font = |family: &str, size: f64| lcmd_core::fonts::FontSpec::new(family, Some(size));
    let set = |key: &str, spec: &lcmd_core::fonts::FontSpec| {
        window.save_config_setting(key, spec).unwrap();
        pump(Duration::from_millis(500));
    };

    // Command line: system monospace by default, then the terminal font.
    let line = window.command_line().unwrap().entry().clone();
    let (default_line, _) = font_of(&line);
    assert!(
        default_line.to_lowercase().contains("mono"),
        "command line defaults to monospace: {default_line}"
    );
    set("appearance.fonts.terminal", &font("DejaVu Serif", 15.0));
    let (family, size) = font_of(&line);
    assert!(family.contains("DejaVu Serif"), "{family}");
    assert!((size - 15.0).abs() < 1.0, "{size}");

    // The terminal, already open, follows live; one opened later too.
    window.toggle_terminal();
    pump(Duration::from_millis(800));
    let vte_font = || {
        window
            .imp()
            .terminal
            .borrow()
            .as_ref()
            .unwrap()
            .font()
            .map(|d| {
                (
                    d.family().unwrap_or_default().to_string(),
                    f64::from(d.size()) / f64::from(gtk::pango::SCALE),
                )
            })
    };
    let (family, size) = vte_font().expect("terminal font set at creation");
    assert!(
        family.contains("DejaVu Serif") && (size - 15.0).abs() < 0.1,
        "{family} {size}"
    );
    set("appearance.fonts.terminal", &font("DejaVu Sans Mono", 13.0));
    let (family, size) = vte_font().unwrap();
    assert!(
        family.contains("DejaVu Sans Mono") && (size - 13.0).abs() < 0.1,
        "{family} {size}"
    );
    let (family, _) = font_of(&line);
    assert!(family.contains("DejaVu Sans Mono"), "{family}");
    window
        .command_line()
        .unwrap()
        .entry()
        .set_text("echo hello");
    let _ = lcmd_app::terminal::Terminal::feed(
        window.imp().terminal.borrow().as_ref().unwrap(),
        "echo terminal-font\n",
    );
    pump(Duration::from_millis(800));
    shot("terminal-font.png");
    set(
        "appearance.fonts.terminal",
        &lcmd_core::fonts::FontSpec::default(),
    );
    assert!(
        vte_font().is_none_or(|(_, size)| (size - 13.0).abs() > 0.1),
        "reset gives VTE its default font"
    );
    let (family, _) = font_of(&line);
    assert!(family.to_lowercase().contains("mono"), "{family}");

    // Path bar and status bar.
    let mut labels = Vec::new();
    collect(window.panel(Side::Left).upcast_ref(), "label", &mut labels);
    let status = labels
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Label>().ok())
        .find(|label| label.is_mapped() && label.text().contains(" item"))
        .expect("status label");
    let (status_default, status_default_size) = font_of(&status);
    set("appearance.fonts.interface", &font("DejaVu Serif", 16.0));
    let (family, size) = font_of(&status);
    assert!(
        family.contains("DejaVu Serif") && (size - 16.0).abs() < 1.0,
        "{family} {size}"
    );
    set(
        "appearance.fonts.interface",
        &lcmd_core::fonts::FontSpec::default(),
    );
    let (family, size) = font_of(&status);
    assert_eq!((family, size), (status_default, status_default_size));

    // Viewer: text lines and the hex view.
    let viewer = crate::viewer::viewer_widget::ViewerWidget::new(listing.join("a.txt"));
    let viewer_window = gtk::Window::new();
    viewer_window.set_default_size(700, 300);
    viewer_window.set_child(Some(viewer.widget()));
    viewer_window.present();
    pump(Duration::from_millis(1000));
    let mut all = Vec::new();
    collect(viewer.widget().upcast_ref(), "label", &mut all);
    let text_label = all
        .iter()
        .filter_map(|w| w.clone().downcast::<gtk::Label>().ok())
        .find(|label| label.text().contains("first line"))
        .unwrap_or_else(|| panic!("text line label in {:?}", all.len()));
    let (family, _) = font_of(&text_label);
    assert!(
        family.to_lowercase().contains("mono"),
        "viewer text defaults to monospace: {family}"
    );
    window
        .save_config_setting("appearance.fonts.viewer", &font("DejaVu Serif", 17.0))
        .unwrap();
    pump(Duration::from_millis(500));
    let (family, size) = font_of(&text_label);
    assert!(
        family.contains("DejaVu Serif") && (size - 17.0).abs() < 1.0,
        "{family} {size}"
    );
    shot("viewer-font.png");
    // The hex view.
    let mut buttons = Vec::new();
    collect(viewer.widget().upcast_ref(), "button", &mut buttons);
    buttons
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .find(|button| button.label().is_some_and(|label| label.ends_with("Hex")))
        .expect("Hex button")
        .emit_clicked();
    pump(Duration::from_millis(800));
    let mut views = Vec::new();
    collect(viewer.widget().upcast_ref(), "textview", &mut views);
    let hex = views.remove(0);
    let (family, size) = font_of(&hex);
    shot("viewer-hex-font.png");
    assert!(
        family.contains("DejaVu Serif") && (size - 17.0).abs() < 1.0,
        "hex {family} {size}"
    );
    window
        .save_config_setting(
            "appearance.fonts.viewer",
            &lcmd_core::fonts::FontSpec::default(),
        )
        .unwrap();
    pump(Duration::from_millis(500));
    assert!(font_of(&hex).0.to_lowercase().contains("mono"));
    viewer_window.close();
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}
