//! GUI tests of custom columns: rendering, sorting, live updates and the header
//! tooltip of a template with an error.
//! Ignored: each must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{
    AppState, ColumnAlign, ColumnConfig, ConfigStore, CustomColumnConfig, Location, Side, SortKey,
    SortSpec,
};

use crate::window::{LcmdWindow, WindowOptions};

struct Harness {
    window: LcmdWindow,
    dir: PathBuf,
    _app: libadwaita::Application,
}

fn definition(id: &str, title: &str, template: &str, align: ColumnAlign) -> CustomColumnConfig {
    CustomColumnConfig {
        id: id.to_owned(),
        title: title.to_owned(),
        template: template.to_owned(),
        align,
        ..CustomColumnConfig::default()
    }
}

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

fn wait(what: &str, condition: &dyn Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        pump(Duration::from_millis(20));
    }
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

impl Harness {
    fn new(id: &str, custom: &[CustomColumnConfig], columns: &[&str]) -> Self {
        libadwaita::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = libadwaita::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let listing = directory.join("listing");
        std::fs::create_dir_all(listing.join("sub")).unwrap();
        std::fs::write(listing.join("a.txt"), "12345").unwrap();
        std::fs::write(listing.join("b.txt"), vec![b'x'; 100]).unwrap();
        std::fs::write(listing.join("c.txt"), vec![b'x'; 30]).unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let mut modes = store.config().view_modes.clone();
        for id in columns {
            modes[0].columns.push(ColumnConfig {
                id: (*id).to_owned(),
                ..ColumnConfig::default()
            });
        }
        store.set("custom_columns", custom).unwrap();
        store.set("view_modes", &modes).unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&listing), Location::local(&listing)),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_view_modes(modes);
        window.set_default_size(1200, 700);
        window.present();
        // One panel: room for every column next to the names.
        gio::prelude::ActionGroupExt::activate_action(&window, "show-only-left", None);
        wait("listing", &|| window.panel(Side::Left).entries().len() == 4);
        pump(Duration::from_millis(400));
        Self {
            window,
            dir: listing,
            _app: app,
        }
    }

    fn panel(&self) -> &crate::panel::PanelView {
        self.window.panel(Side::Left)
    }

    fn titles(&self) -> Vec<String> {
        let columns = self.panel().view().columns();
        (0..columns.n_items())
            .filter_map(|index| columns.item(index).and_downcast::<gtk::ColumnViewColumn>())
            .filter(gtk::ColumnViewColumn::is_visible)
            .filter_map(|column| column.title().map(|title| title.to_string()))
            .collect()
    }

    fn column(&self, title: &str) -> gtk::ColumnViewColumn {
        let columns = self.panel().view().columns();
        (0..columns.n_items())
            .filter_map(|index| columns.item(index).and_downcast::<gtk::ColumnViewColumn>())
            .find(|column| column.title().as_deref() == Some(title))
            .unwrap_or_else(|| panic!("no column {title}"))
    }

    fn labels(&self) -> Vec<gtk::Label> {
        let mut found = Vec::new();
        collect(self.panel().view().upcast_ref(), "label", &mut found);
        found
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
            .collect()
    }

    fn texts(&self) -> Vec<String> {
        self.labels()
            .iter()
            .map(|label| label.text().into())
            .collect()
    }

    fn names(&self) -> Vec<String> {
        self.panel()
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    }

    fn sort_key(&self) -> SortKey {
        self.window.tab_settings(Side::Left).0.key
    }

    /// The header widget (button) of the column at `position` of the view.
    fn header(&self, title: &str) -> gtk::Widget {
        let columns = self.panel().view().columns();
        let position = (0..columns.n_items())
            .position(|index| {
                columns
                    .item(index)
                    .and_downcast::<gtk::ColumnViewColumn>()
                    .is_some_and(|column| column.title().as_deref() == Some(title))
            })
            .unwrap();
        let header = self
            .panel()
            .view()
            .first_child()
            .filter(|widget| widget.css_name() == "header")
            .expect("header row");
        let mut child = header.first_child();
        for _ in 0..position {
            child = child.and_then(|widget| widget.next_sibling());
        }
        child.expect("header cell")
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn custom_columns_render_sort_and_follow_the_config() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    let harness = Harness::new(
        "customcolumns",
        &[
            definition("label", "Label", "{name}-{size}", ColumnAlign::Start),
            definition("uid", "Owner", r#"{entry["unix.uid"]}"#, ColumnAlign::Start),
            definition("num", "Number", "{size}", ColumnAlign::End),
            definition("broken", "Broken", "{name +}", ColumnAlign::Start),
            definition("unused", "Unused", "{name}", ColumnAlign::Start),
        ],
        &[
            "custom:label",
            "custom:uid",
            "custom:num",
            "custom:broken",
            "custom:missing",
        ],
    );

    // The built-in columns keep their place; the custom ones follow in the
    // configured order. "custom:missing" has no definition and is not shown.
    assert_eq!(
        harness.titles(),
        [
            "Name", "Size", "Date", "Attr", "Label", "Owner", "Number", "Broken"
        ]
    );

    // Cell texts: templates, the real owner and right alignment.
    let uid = std::fs::metadata(harness.dir.join("a.txt")).unwrap().uid();
    let texts = harness.texts();
    for expected in ["a.txt-5", "b.txt-100", "c.txt-30", &uid.to_string(), "100"] {
        assert!(
            texts.iter().any(|text| text == expected),
            "{expected:?} missing in {texts:?}"
        );
    }
    let number = harness
        .labels()
        .into_iter()
        .find(|label| label.text() == "100")
        .unwrap();
    assert!((number.xalign() - 1.0).abs() < f32::EPSILON);
    let label = harness
        .labels()
        .into_iter()
        .find(|label| label.text() == "a.txt-5")
        .unwrap();
    assert!(label.xalign().abs() < f32::EPSILON);

    // A template with an error: the column is there with empty cells and the
    // header says why.
    pump(Duration::from_millis(200));
    let tooltip = harness
        .header("Broken")
        .tooltip_text()
        .expect("error tooltip on the header");
    assert!(tooltip.contains("template"), "{tooltip}");
    assert!(harness.header("Number").tooltip_text().is_none());

    // Sorting by a header click: numbers by value, both directions; directories
    // stay first.
    assert_eq!(harness.names(), ["sub", "a.txt", "b.txt", "c.txt"]);
    let column = harness.column("Number");
    harness
        .panel()
        .view()
        .sort_by_column(Some(&column), gtk::SortType::Descending);
    wait("sort by the custom column", &|| {
        harness.sort_key() == SortKey::Custom("num".to_owned())
    });
    wait("descending order", &|| {
        harness.names() == ["sub", "b.txt", "c.txt", "a.txt"]
    });
    assert!(!harness.window.tab_settings(Side::Left).0.ascending);
    harness
        .panel()
        .view()
        .sort_by_column(Some(&column), gtk::SortType::Ascending);
    wait("ascending order", &|| {
        harness.names() == ["sub", "a.txt", "c.txt", "b.txt"]
    });
    // The broken column sorts too (every row is empty: by name).
    let broken = harness.column("Broken");
    harness
        .panel()
        .view()
        .sort_by_column(Some(&broken), gtk::SortType::Ascending);
    wait("sort by the broken column", &|| {
        harness.sort_key() == SortKey::Custom("broken".to_owned())
    });
    assert_eq!(harness.names(), ["sub", "a.txt", "b.txt", "c.txt"]);
    harness
        .panel()
        .view()
        .sort_by_column(Some(&column), gtk::SortType::Descending);
    wait("descending again", &|| {
        harness.names() == ["sub", "b.txt", "c.txt", "a.txt"]
    });

    // Saving other settings keeps the definitions and the `custom:` columns.
    let before = harness.window.config_snapshot();
    harness
        .window
        .save_config_setting("view_modes", &harness.window.view_modes())
        .unwrap();
    let after = harness.window.config_snapshot();
    assert_eq!(after.custom_columns, before.custom_columns);
    let ids: Vec<_> = after.view_modes[0]
        .columns
        .iter()
        .map(|column| column.id.as_str())
        .collect();
    assert!(
        ids.contains(&"custom:label") && ids.contains(&"custom:missing"),
        "{ids:?}"
    );
    assert_eq!(
        harness.titles(),
        [
            "Name", "Size", "Date", "Attr", "Label", "Owner", "Number", "Broken"
        ]
    );

    // Live update: a changed template re-renders, and the sort follows it.
    let mut changed = after.custom_columns.clone();
    changed[0].template = "{name.to_upper()}".to_owned();
    changed[2].template = "{-size}".to_owned();
    harness
        .window
        .save_config_setting("custom_columns", &changed)
        .unwrap();
    wait("re-rendered cells", &|| {
        harness.texts().iter().any(|text| text == "A.TXT")
    });
    assert!(!harness.texts().iter().any(|text| text == "a.txt-5"));
    wait("sorted by the new template", &|| {
        harness.names() == ["sub", "a.txt", "c.txt", "b.txt"]
    });

    // A removed column is gone, and a sort by it falls back to the default.
    changed.retain(|definition| definition.id != "num");
    harness
        .window
        .save_config_setting("custom_columns", &changed)
        .unwrap();
    wait("column removed", &|| {
        !harness.titles().contains(&"Number".to_owned())
    });
    let default = SortSpec::default();
    assert_eq!(harness.sort_key(), default.key);
    assert_eq!(harness.names(), ["sub", "a.txt", "b.txt", "c.txt"]);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_template_that_never_ends_is_stopped_and_reported() {
    let harness = Harness::new(
        "columnrunaway",
        &[definition(
            "loop",
            "Loop",
            "{ loop { } }",
            ColumnAlign::Start,
        )],
        &["custom:loop"],
    );
    // More rows than failures the column is allowed.
    for index in 0..40 {
        std::fs::write(harness.dir.join(format!("f{index:02}.txt")), "x").unwrap();
    }
    harness.window.dispatch(lcmd_core::Msg::Refresh);
    wait("listing", &|| harness.panel().entries().len() == 44);
    let definition = crate::panel::custom_columns::current();
    wait("the column gives up", &|| {
        definition.get("loop").unwrap().gave_up()
    });
    wait("the report", &|| {
        let mut labels = Vec::new();
        collect(harness.window.upcast_ref(), "label", &mut labels);
        labels.iter().any(|widget| {
            widget
                .downcast_ref::<gtk::Label>()
                .is_some_and(|label| label.text().contains("“Loop” stopped"))
        })
    });
    wait("the header tooltip", &|| {
        harness
            .header("Loop")
            .tooltip_text()
            .is_some_and(|text| text.contains("does not finish"))
    });
    harness.window.close();
}
