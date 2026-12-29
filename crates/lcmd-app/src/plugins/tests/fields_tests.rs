//! GUI tests of the fields of metadata plugins: custom columns, sorting by
//! them, the column editor, Properties and multi-rename. They use the Python
//! test plugin of `crates/lcmd-plugin`. Ignored: each GUI test runs in its own
//! process.

use crate::tests::patience::PATIENCE;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use lcmd_core::plugins::{Origin, standard_folders};
use lcmd_core::{
    AppState, ColumnConfig, ConfigStore, CustomColumnConfig, Location, Msg, PluginsConfig, Side,
    SortKey,
};
use libadwaita as adw;

use crate::window::{LcmdWindow, WindowOptions};

const ID: &str = "test.python";
const NUMBER: &str = "plugin.test.python.facts.number";

const MANIFEST: &str = r#"id = "test.python"
name = "Boxes <b>"
version = "1.0"
protocol = 1
[program]
interpreter = "python3"
file = "test_plugin.py"

[[provides]]
kind = "metadata"
id = "facts"
name = "Facts"
suffixes = [".facts"]
[[provides.fields]]
id = "text"
label = "First line"
type = "text"
[[provides.fields]]
id = "number"
label = "Bytes"
type = "number"
unit = "B!"

# The test plugin has these kinds too, and says so.
[[provides]]
kind = "filesystem"
scheme = "own"
label = "Own"

[[provides]]
kind = "archive"
type = "box"
label = "Box"
suffixes = [".box"]
"#;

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

#[track_caller]
fn wait(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        pump(Duration::from_millis(20));
    }
}

fn collect(widget: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(widget.clone());
    let mut child = widget.first_child();
    while let Some(current) = child {
        child = current.next_sibling();
        collect(&current, out);
    }
}

fn named<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>, name: &str) -> Option<T> {
    let mut all = Vec::new();
    collect(root.upcast_ref(), &mut all);
    all.into_iter()
        .find(|widget| widget.widget_name() == name)
        .and_then(|widget| widget.downcast().ok())
}

fn install() {
    let folder = standard_folders()
        .into_iter()
        .find(|folder| folder.origin == Origin::User)
        .unwrap()
        .path
        .join(ID);
    assert!(
        std::env::var_os("XDG_DATA_HOME").is_some(),
        "GUI tests run with their own data folder (tools/test-in-container.sh)"
    );
    std::fs::create_dir_all(&folder).unwrap();
    for (name, text) in [
        ("plugin.toml", MANIFEST),
        (
            "test_plugin.py",
            include_str!("../../../../lcmd-plugin/tests/python/test_plugin.py"),
        ),
        (
            "lcmd_plugin.py",
            include_str!("../../../../../plugins/python/lcmd_plugin.py"),
        ),
    ] {
        std::fs::write(folder.join(name), text).unwrap();
    }
}

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    _app: adw::Application,
}

impl Harness {
    /// A window with the plugin on, three files it reads and one it does not,
    /// and the custom column "Bytes" of its field.
    fn new(name: &str) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{name}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        for folder in ["config", "files"] {
            std::fs::create_dir_all(directory.join(folder)).unwrap();
        }
        // By size the order is b, c, a: not the order of the names.
        for (file, line, size) in [
            ("a.facts", "alpha", 300),
            ("b.facts", "beta", 100),
            ("c.facts", "gamma", 200),
            ("d.txt", "delta", 50),
        ] {
            let mut text = format!("{line}\n");
            text.push_str(&"x".repeat(size - text.len()));
            std::fs::write(directory.join("files").join(file), text).unwrap();
        }
        install();
        let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let mut plugins = PluginsConfig::default();
        plugins.turn_on(&lcmd_core::plugins::find_plugins(&standard_folders())[0]);
        store.set("plugins.trusted", &plugins.trusted).unwrap();
        let column = CustomColumnConfig {
            id: "bytes".into(),
            title: "Bytes".into(),
            template: format!(r#"{{entry["{NUMBER}"]}}"#),
            ..CustomColumnConfig::default()
        };
        store.set("custom_columns", &[column]).unwrap();
        let mut modes = store.config().view_modes.clone();
        modes[0].columns.push(ColumnConfig {
            id: "custom:bytes".into(),
            ..ColumnConfig::default()
        });
        store.set("view_modes", &modes).unwrap();
        store.save().unwrap();
        let config = store.config().clone();
        let files = Location::local(directory.join("files"));
        let window = LcmdWindow::new(
            &app,
            AppState::new(files.clone(), files),
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_view_modes(modes);
        window.set_default_size(1200, 750);
        window.present();
        wait("listing", || window.panel(Side::Left).entries().len() == 4);
        Self {
            window,
            directory,
            _app: app,
        }
    }

    fn names(&self) -> Vec<String> {
        self.window
            .panel(Side::Left)
            .entries()
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    }

    /// The labels of the left panel that are a cell of the column.
    fn cells(&self) -> Vec<String> {
        let mut all = Vec::new();
        collect(self.window.panel(Side::Left).view().upcast_ref(), &mut all);
        let mut cells: Vec<String> = all
            .into_iter()
            .filter(gtk::Widget::is_mapped)
            .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
            .map(|label| label.text().to_string())
            .filter(|text| text.ends_with(" B!"))
            .collect();
        cells.sort();
        cells
    }

    fn column(&self) -> gtk::ColumnViewColumn {
        let columns = self.window.panel(Side::Left).view().columns();
        (0..columns.n_items())
            .filter_map(|index| columns.item(index).and_downcast::<gtk::ColumnViewColumn>())
            .find(|column| column.title().as_deref() == Some("Bytes"))
            .expect("the column")
    }

    /// Selects the file and opens its properties.
    fn properties(&self, name: &str) -> adw::Dialog {
        let entry = self
            .window
            .panel(Side::Left)
            .entries()
            .into_iter()
            .find(|entry| entry.name.to_str() == Some(name))
            .unwrap();
        crate::properties::open(
            &self.window,
            vec![(*entry).clone()],
            Side::Left,
            crate::properties::Page::General,
        );
        wait("the properties", || self.window.visible_dialog().is_some());
        self.window.visible_dialog().unwrap()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.window.close();
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn fields_fill_their_column_sort_it_and_go_with_the_plugin() {
    let harness = Harness::new("pfcolumn");
    wait("the values", || {
        harness.cells() == ["100 B!", "200 B!", "300 B!"]
    });
    assert_eq!(harness.names(), ["a.facts", "b.facts", "c.facts", "d.txt"]);

    let column = harness.column();
    let view = harness.window.panel(Side::Left).view();
    view.sort_by_column(Some(&column), gtk::SortType::Descending);
    // The file without the field comes first or last, the others by value.
    wait("sorted by the field", || {
        let names: Vec<_> = harness
            .names()
            .into_iter()
            .filter(|name| name != "d.txt")
            .collect();
        names == ["a.facts", "c.facts", "b.facts"]
    });
    assert_eq!(
        harness.window.tab_settings(Side::Left).0.key,
        SortKey::Custom("bytes".to_owned())
    );
    view.sort_by_column(Some(&column), gtk::SortType::Ascending);
    wait("ascending", || {
        let names: Vec<_> = harness
            .names()
            .into_iter()
            .filter(|name| name != "d.txt")
            .collect();
        names == ["b.facts", "c.facts", "a.facts"]
    });

    // A listing read again with a changed file reads the file again, and the
    // order follows.
    std::fs::write(harness.directory.join("files/b.facts"), "x".repeat(400)).unwrap();
    harness.window.dispatch(Msg::Refresh);
    wait("the new value and order", || {
        harness.cells() == ["200 B!", "300 B!", "400 B!"]
            && harness
                .names()
                .iter()
                .filter(|name| *name != "d.txt")
                .eq(["c.facts", "a.facts", "b.facts"])
    });

    // Turned off: the column stays and is empty.
    crate::plugins::apply(&PluginsConfig::default());
    wait("empty cells", || harness.cells().is_empty());
    harness.column();
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn properties_show_the_fields_in_a_group_of_the_plugin() {
    let harness = Harness::new("pfprops");
    let dialog = harness.properties("a.facts");
    let row = format!("properties-field-{NUMBER}");
    wait("the field", || {
        named::<adw::ActionRow>(&dialog, &row).is_some()
    });
    let number = named::<adw::ActionRow>(&dialog, &row).unwrap();
    assert_eq!(number.title(), "Bytes");
    assert_eq!(number.subtitle().as_deref(), Some("300 B!"));
    let text = named::<adw::ActionRow>(&dialog, "properties-field-plugin.test.python.facts.text")
        .expect("the text");
    assert_eq!(text.subtitle().as_deref(), Some("alpha"));
    // The name of the plugin is text, not markup.
    let group = named::<adw::PreferencesGroup>(&dialog, "properties-plugin-test.python.facts")
        .expect("the group");
    let mut inside = Vec::new();
    collect(group.upcast_ref(), &mut inside);
    assert!(
        inside
            .iter()
            .filter_map(|widget| widget.downcast_ref::<gtk::Label>())
            .any(|label| label.text() == "Boxes <b>"),
        "the title as the manifest has it"
    );
    assert!(
        group.description().is_none_or(|text| text.is_empty()),
        "an only group of a plugin has no name under its title"
    );
    dialog.force_close();
    wait("closed", || harness.window.visible_dialog().is_none());

    // A file the plugin does not read has no group.
    let dialog = harness.properties("d.txt");
    pump(Duration::from_millis(600));
    assert!(named::<adw::ActionRow>(&dialog, &row).is_none());
    assert!(
        named::<adw::PreferencesGroup>(&dialog, "properties-plugin-test.python.facts").is_none()
    );
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn multi_rename_waits_for_the_fields_its_mask_uses() {
    let harness = Harness::new("pfrename");
    let state = harness.window.state_snapshot();
    for entry in &state.panel(Side::Left).active_tab().listing.entries {
        if entry.name.to_string_lossy().ends_with(".facts") {
            harness.window.dispatch(Msg::ToggleMarkEntry(entry.key()));
        }
    }
    harness.window.operations().multi_rename();
    wait("the tool", || {
        crate::tools::multi_rename::current().is_some()
    });
    let tool = crate::tools::multi_rename::current().unwrap();
    tool.widget::<gtk::Entry>("name_mask")
        .set_text(r#"[=entry["plugin.test.python.facts.text"]]-[N]"#);
    wait("the names with the values", || {
        tool.flush();
        let names: Vec<_> = tool.preview().into_iter().map(|row| row.1).collect();
        names == ["alpha-a.facts", "beta-b.facts", "gamma-c.facts"]
    });
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_column_editor_offers_the_fields_of_plugins() {
    let harness = Harness::new("pfeditor");
    let (_, root) = crate::settings::test_open_panels(&harness.window);
    pump(Duration::from_millis(600));
    named::<gtk::Button>(&root, "custom-columns-add")
        .expect("add button")
        .emit_clicked();
    wait("the form", || {
        harness
            .window
            .visible_dialog()
            .is_some_and(|dialog| named::<adw::ComboRow>(&dialog, "custom-column-sample").is_some())
    });
    pump(Duration::from_millis(400));
    let dialog = harness.window.visible_dialog().unwrap();
    let ready = named::<adw::ComboRow>(&dialog, "custom-column-sample").unwrap();
    let model = ready.model().and_downcast::<gtk::StringList>().unwrap();
    let at = (0..model.n_items())
        .find(|index| model.string(*index).as_deref() == Some("Bytes (Boxes <b>)"))
        .expect("the field of the plugin");
    ready.set_selected(at);
    let template = named::<gtk::Entry>(&dialog, "custom-column-template").unwrap();
    assert_eq!(template.text(), format!(r#"{{entry["{NUMBER}"]}}"#));
    // The preview reads the files and writes the value with its unit.
    let preview = named::<gtk::ListBox>(&dialog, "custom-column-preview").unwrap();
    wait("the preview", || {
        let mut child = preview.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if let Some(row) = widget.downcast_ref::<adw::ActionRow>()
                && row.subtitle().is_some_and(|text| text.ends_with(" B!"))
            {
                return true;
            }
        }
        false
    });
}
