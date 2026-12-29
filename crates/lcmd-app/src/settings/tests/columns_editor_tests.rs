//! GUI tests of the Custom columns group in Preferences and its form.
//! Ignored: each GUI test runs in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, CustomColumnConfig, Location, Side, ViewModeConfig};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::settings::columns_editor::LAST_EDITOR;
use crate::window::{LcmdWindow, WindowOptions};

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

struct Harness {
    app: adw::Application,
    store: Rc<RefCell<Option<ConfigStore>>>,
    directory: PathBuf,
}

const FILES: usize = 8;

impl Harness {
    fn new(name: &str, columns: &[CustomColumnConfig], shown: &[&str]) -> Self {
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
        std::fs::create_dir_all(directory.join("config")).unwrap();
        std::fs::create_dir_all(directory.join("files")).unwrap();
        for index in 0..FILES {
            std::fs::write(
                directory.join(format!("files/file{index}.txt")),
                vec![b'x'; 1024 * (index + 1)],
            )
            .unwrap();
        }
        let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        let mut modes = store.config().view_modes.clone();
        for id in shown {
            lcmd_core::set_view_column(&mut modes[0], id, true);
        }
        store.set("view_modes", &modes).unwrap();
        store.set("custom_columns", columns).unwrap();
        Self {
            app,
            store: Rc::new(RefCell::new(Some(store))),
            directory,
        }
    }

    fn window(&self) -> LcmdWindow {
        let files = Location::local(self.directory.join("files"));
        let state = AppState::new(files.clone(), files);
        let config = self.store.borrow().as_ref().unwrap().config().clone();
        let window = LcmdWindow::new(
            &self.app,
            state,
            WindowOptions {
                show_parent: false,
                parallelism: 1,
                config: config.clone(),
                config_store: self.store.clone(),
            },
        );
        window.set_view_modes(config.view_modes);
        window.set_default_size(1100, 800);
        window.present();
        // One panel: room for every column next to the names. A second
        // window starts with the layout of the first.
        if window.panel(Side::Right).get_visible() {
            gio::prelude::ActionGroupExt::activate_action(&window, "show-only-left", None);
        }
        wait("listing", &|| {
            window.panel(Side::Left).entries().len() == FILES
        });
        pump(Duration::from_millis(300));
        window
    }

    fn columns(&self) -> Vec<CustomColumnConfig> {
        self.store
            .borrow()
            .as_ref()
            .unwrap()
            .config()
            .custom_columns
            .clone()
    }

    fn modes(&self) -> Vec<ViewModeConfig> {
        self.store
            .borrow()
            .as_ref()
            .unwrap()
            .config()
            .view_modes
            .clone()
    }

    fn view_ids(&self, mode: &str) -> Vec<String> {
        self.modes()
            .iter()
            .find(|candidate| candidate.id == mode)
            .expect("view mode")
            .columns
            .iter()
            .filter(|column| column.visible)
            .map(|column| column.id.clone())
            .collect()
    }
}

fn column(id: &str, title: &str, template: &str) -> CustomColumnConfig {
    CustomColumnConfig {
        id: id.to_owned(),
        title: title.to_owned(),
        template: template.to_owned(),
        ..CustomColumnConfig::default()
    }
}

/// The headers of the visible columns of the left panel.
fn headers(window: &LcmdWindow) -> Vec<String> {
    let columns = window.panel(Side::Left).view().columns();
    (0..columns.n_items())
        .filter_map(|index| columns.item(index).and_downcast::<gtk::ColumnViewColumn>())
        .filter(gtk::ColumnViewColumn::is_visible)
        .filter_map(|column| column.title().map(|title| title.to_string()))
        .collect()
}

/// Preferences on the Panels page.
struct Page {
    root: gtk::Widget,
}

impl Page {
    fn open(window: &LcmdWindow) -> Self {
        let (_, root) = crate::settings::test_open_panels(window);
        pump(Duration::from_millis(600));
        Self { root }
    }

    fn row(&self, index: usize) -> Option<adw::ActionRow> {
        named(&self.root, &format!("custom-column-row-{index}"))
    }

    fn click(&self, index: usize, button: &str) {
        let row = self.row(index).expect("column row");
        named::<gtk::Button>(&row, button)
            .expect("button")
            .emit_clicked();
    }

    fn add(&self) {
        named::<gtk::Button>(&self.root, "custom-columns-add")
            .expect("add button")
            .emit_clicked();
    }
}

/// The add or edit form that is open.
struct Form {
    dialog: adw::Dialog,
}

impl Form {
    fn current(window: &LcmdWindow) -> Self {
        wait("the form", &|| {
            window.visible_dialog().is_some_and(|dialog| {
                named::<gtk::Entry>(&dialog, "custom-column-template").is_some()
            })
        });
        pump(Duration::from_millis(400));
        Self {
            dialog: window.visible_dialog().expect("dialog"),
        }
    }

    fn get<T: IsA<gtk::Widget>>(&self, name: &str) -> T {
        named(&self.dialog, name).unwrap_or_else(|| panic!("no widget {name}"))
    }

    fn title(&self) -> adw::EntryRow {
        self.get("custom-column-title")
    }

    fn template(&self) -> gtk::Entry {
        self.get("custom-column-template")
    }

    fn view(&self, id: &str) -> adw::SwitchRow {
        self.get(&format!("custom-column-view-{id}"))
    }

    fn save(&self) -> gtk::Button {
        self.get("custom-column-save")
    }

    fn error(&self) -> Option<String> {
        let label = self.get::<gtk::Label>("custom-column-error");
        label.is_visible().then(|| label.label().into())
    }

    /// The preview rows as (file, cell).
    fn preview(&self) -> Vec<(String, String)> {
        let list = self.get::<gtk::ListBox>("custom-column-preview");
        if !list.is_visible() {
            return Vec::new();
        }
        let mut rows = Vec::new();
        let mut child = list.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if let Some(row) = widget.downcast_ref::<adw::ActionRow>() {
                rows.push((
                    row.title().into(),
                    row.subtitle().unwrap_or_default().into(),
                ));
            }
        }
        rows
    }
}

fn gone(window: &LcmdWindow) {
    wait("the dialog closes", &|| {
        window
            .visible_dialog()
            .is_none_or(|dialog| named::<gtk::Entry>(&dialog, "custom-column-template").is_none())
    });
    pump(Duration::from_millis(300));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn custom_columns_are_added_edited_duplicated_and_removed() {
    let mut hand = column("hand", "By hand", "{name}");
    hand.extra
        .insert("future".to_owned(), toml::Value::Integer(7));
    let harness = Harness::new("ceflow", &[hand], &["custom:hand"]);
    let window = harness.window();
    let page = Page::open(&window);

    page.add();
    let form = Form::current(&window);
    assert!(!form.save().is_sensitive(), "nothing to add yet");
    assert!(
        form.view("full").is_active(),
        "the view of the active panel"
    );
    // A ready-made template fills the title, the template and the alignment.
    form.get::<adw::ComboRow>("custom-column-sample")
        .set_selected(1);
    assert_eq!(form.title().text(), "Size in KiB");
    assert_eq!(form.template().text(), "{size / 1024}");
    assert_eq!(
        form.get::<adw::ComboRow>("custom-column-align").selected(),
        1
    );
    form.title().set_text("KiB");
    wait("the preview", &|| !form.preview().is_empty());
    assert_eq!(form.preview()[0], ("file0.txt".to_owned(), "1".to_owned()));
    assert!(form.save().is_sensitive());
    form.save().emit_clicked();
    gone(&window);

    let columns = harness.columns();
    assert_eq!(columns.len(), 2);
    assert_eq!(columns[1].id, "kib");
    assert_eq!(columns[1].align, lcmd_core::ColumnAlign::End);
    assert!(harness.view_ids("full").contains(&"custom:kib".to_owned()));
    wait("the column in the panel", &|| {
        headers(&window).contains(&"KiB".to_owned())
    });
    // Preferences follows: the list and the columns of the view mode.
    assert_eq!(page.row(1).expect("row").title(), "KiB");
    wait("the view mode rows", &|| {
        named::<gtk::ListBoxRow>(&page.root, "custom:kib").is_some()
    });
    wait("focus on the new row", &|| {
        gtk::prelude::GtkWindowExt::focus(&window)
            .is_some_and(|focus| page.row(1).is_some_and(|row| focus.is_ancestor(&row)))
    });

    // Editing keeps the id and the unknown keys; the switch hides the column.
    page.click(0, "custom-column-edit");
    let form = Form::current(&window);
    assert_eq!(form.title().text(), "By hand");
    form.title().set_text("Renamed");
    form.template().set_text("{stem(name)}");
    form.view("full").set_active(false);
    form.save().emit_clicked();
    gone(&window);
    let columns = harness.columns();
    assert_eq!(columns[0].id, "hand");
    assert_eq!(columns[0].title, "Renamed");
    assert_eq!(
        columns[0].extra.get("future"),
        Some(&toml::Value::Integer(7))
    );
    assert!(!harness.view_ids("full").contains(&"custom:hand".to_owned()));
    wait("the column is hidden", &|| {
        !headers(&window)
            .iter()
            .any(|title| title == "Renamed" || title == "By hand")
    });

    page.click(1, "custom-column-duplicate");
    let form = Form::current(&window);
    assert_eq!(form.title().text(), "KiB (copy)");
    assert!(form.view("full").is_active(), "shown where the original is");
    form.save().emit_clicked();
    gone(&window);
    assert_eq!(harness.columns()[2].id, "kib-copy");

    // Removed at once, and taken out of the views; Undo puts both back.
    let before = (harness.columns(), harness.view_ids("full"));
    page.click(1, "custom-column-remove");
    wait("removed", &|| harness.columns().len() == 2);
    assert!(!harness.view_ids("full").contains(&"custom:kib".to_owned()));
    assert!(window.undo_removal());
    wait("back", &|| harness.columns().len() == 3);
    assert_eq!((harness.columns(), harness.view_ids("full")), before);
    wait("the column is shown again", &|| {
        headers(&window).contains(&"KiB".to_owned())
    });
    wait("its row", &|| page.row(2).is_some());
    page.click(1, "custom-column-remove");
    wait("removed", &|| harness.columns().len() == 2);
    assert!(
        !harness
            .modes()
            .iter()
            .any(|mode| mode.columns.iter().any(|c| c.id == "custom:kib"))
    );
    wait("the column leaves the panel", &|| {
        !headers(&window).contains(&"KiB".to_owned())
    });
    assert!(headers(&window).contains(&"KiB (copy)".to_owned()));
    // The saved files hold it all, with the unknown key.
    let text = crate::tests::test_input::config_files_text(&harness.directory.join("config"));
    assert!(text.contains("future = 7"), "{text}");
    assert!(!text.contains("custom:kib\""), "{text}");
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn custom_columns_apply_in_every_window() {
    let harness = Harness::new("cewindows", &[column("a", "Alpha", "{name}")], &[]);
    let first = harness.window();
    let second = harness.window();
    let other = Page::open(&second);
    let page = Page::open(&first);
    page.add();
    let form = Form::current(&first);
    form.title().set_text("Beta");
    form.template().set_text("{size}");
    form.save().emit_clicked();
    gone(&first);
    for window in [&first, &second] {
        wait("the column in each window", &|| {
            headers(window).contains(&"Beta".to_owned())
        });
    }
    wait("the other window's Preferences", &|| other.row(1).is_some());
    wait("its view mode rows", &|| {
        named::<gtk::ListBoxRow>(&other.root, "custom:beta").is_some()
    });

    // A form stays on its column when another window changes the list.
    page.click(1, "custom-column-edit");
    let form = Form::current(&first);
    let remove = |index: usize| {
        other.click(index, "custom-column-remove");
        pump(Duration::from_millis(500));
    };
    remove(0);
    form.template().set_text("{size} B");
    form.save().emit_clicked();
    gone(&first);
    let columns = harness.columns();
    assert_eq!(columns.len(), 1, "{columns:?}");
    assert_eq!(columns[0].id, "beta");
    assert_eq!(columns[0].template, "{size} B");

    remove(0);
    for window in [&first, &second] {
        wait("the column leaves each window", &|| {
            !headers(window).contains(&"Beta".to_owned())
        });
    }
    wait("the first window's Preferences", &|| page.row(0).is_none());
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_broken_template_is_explained_and_not_saved() {
    let harness = Harness::new("cebroken", &[], &[]);
    let window = harness.window();
    let page = Page::open(&window);
    page.add();
    let form = Form::current(&window);
    form.title().set_text("Broken");
    form.template().set_text("{name +}");
    let error = form.error().expect("an error");
    assert!(error.contains("line 1, column 8"), "{error}");
    assert!(!form.save().is_sensitive());
    assert_eq!(form.preview(), []);
    form.template().set_text("{name");
    assert!(form.error().is_some());
    // An error of one file shows in its row only.
    form.template().set_text("{1 / (size - 2048)}");
    assert!(form.error().is_none());
    assert!(form.save().is_sensitive());
    wait("the preview", &|| form.preview().len() == 5);
    let rows = form.preview();
    assert!(rows[1].1.contains("error"), "{rows:?}");
    assert_eq!(rows[2].1, "0", "{rows:?}");
    // An endless loop is stopped by the limits, and such a column is not
    // added.
    form.template().set_text("{ loop { } }");
    wait("the limit", &|| {
        form.preview()
            .first()
            .is_some_and(|row| row.1.contains("too many operations"))
    });
    wait("Add greyed out", &|| !form.save().is_sensitive());
    let error = form.error().expect("why");
    assert!(
        error.contains("cannot be saved") && error.contains("too many operations"),
        "{error}"
    );
    // Nor is one that fails for every file, even when Add is used before the
    // preview shows it.
    form.template().set_text("{no_such_function(name)}");
    form.save().emit_clicked();
    assert!(!form.save().is_sensitive());
    assert_eq!(harness.columns(), []);
    // Mending the template gives Add back.
    form.template().set_text("{size}");
    assert!(form.save().is_sensitive());
    assert_eq!(form.error(), None);
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_preview_follows_the_cursor() {
    let harness = Harness::new("cepreview", &[column("a", "A", "{name}")], &[]);
    let window = harness.window();
    let panel = window.panel(Side::Left);
    panel
        .view()
        .model()
        .and_downcast::<gtk::SingleSelection>()
        .expect("selection")
        .set_selected(5);
    wait("the cursor", &|| {
        panel
            .selected_entry()
            .is_some_and(|entry| entry.name == "file5.txt")
    });
    let page = Page::open(&window);
    page.click(0, "custom-column-edit");
    let form = Form::current(&window);
    wait("the preview", &|| form.preview().len() == 5);
    let names: Vec<_> = form.preview().into_iter().map(|row| row.0).collect();
    assert_eq!(
        names,
        [
            "file3.txt",
            "file4.txt",
            "file5.txt",
            "file6.txt",
            "file7.txt"
        ]
    );
    form.template().set_text("{fmt_size(size)}!");
    wait("updated while typing", &|| {
        form.preview()
            .get(2)
            .is_some_and(|row| row.1 == "6.00 KiB!")
    });
}

/// Presses `keys` for real.
fn type_keys(keys: &[&str]) {
    let status = crate::tests::test_input::command("send_keys")
        .args(keys)
        .status()
        .expect("python3");
    assert!(status.success(), "key injection failed");
    pump(Duration::from_millis(300));
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_template_is_completed_with_the_keyboard() {
    let harness = Harness::new("cekeys", &[], &[]);
    let window = harness.window();
    let page = Page::open(&window);
    page.add();
    let form = Form::current(&window);
    form.title().set_text("Typed");
    let template = form.template();
    template.grab_focus();
    pump(Duration::from_millis(200));
    let editor = LAST_EDITOR.with(|editor| editor.borrow().clone().expect("an editor"));
    // Outside braces nothing opens.
    type_keys(&["s", "i"]);
    assert!(!editor.popup_open());
    template.set_text("");
    type_keys(&["Shift_L+braceleft", "s", "i"]);
    wait("the popup", &|| editor.popup_open());
    assert_eq!(editor.labels()[0], "size");
    assert_eq!(editor.value("size").as_deref(), Some("= 1024"));
    type_keys(&["Return"]);
    assert_eq!(template.text(), "{size", "Enter inserts and does not save");
    assert!(
        template.selection_bounds().is_none(),
        "typing goes on after it"
    );
    assert!(window.visible_dialog().is_some());
    // The properties of the file system, inside the quotes.
    template.set_text("");
    type_keys(&[
        "Shift_L+braceleft",
        "e",
        "n",
        "t",
        "r",
        "y",
        "bracketleft",
        "Shift_L+quotedbl",
    ]);
    wait("the keys", &|| {
        editor.popup_open() && editor.labels().iter().any(|label| label == "unix.mode")
    });
    // Each system has its own properties; those of the others have no value.
    let (here, elsewhere) = if cfg!(windows) {
        ("win.system", "unix.inode")
    } else {
        ("unix.inode", "win.system")
    };
    assert!(editor.value(here).is_some_and(|v| v.starts_with("= ")));
    assert_eq!(editor.value(elsewhere).as_deref(), Some("no value"));
    type_keys(&["u", "n", "i", "x", "period", "u", "i", "Tab"]);
    assert_eq!(template.text(), "{entry[\"unix.uid\"]");
    // Escape closes the list and leaves the form; Ctrl+Space opens it again.
    type_keys(&["Shift_L+braceright", "space", "Shift_L+braceleft"]);
    type_keys(&["Control_L+space"]);
    assert!(editor.popup_open());
    type_keys(&["Escape"]);
    assert!(!editor.popup_open());
    assert!(named::<gtk::Entry>(&form.dialog, "custom-column-template").is_some());
    assert!(window.visible_dialog().is_some(), "the form stays open");
    type_keys(&["n", "a", "m", "e", "Shift_L+braceright", "Return"]);
    gone(&window);
    assert_eq!(
        harness.columns()[0].template,
        "{entry[\"unix.uid\"]} {name}",
        "Enter saves when no list is open"
    );
}

fn shot(name: &str) {
    let Some(dir) = std::env::var_os("LCMD_SHOT_DIR").map(PathBuf::from) else {
        return;
    };
    pump(Duration::from_millis(500));
    // The screen: popovers are surfaces of their own.
    let status = std::process::Command::new("import")
        .args(["-window", "root"])
        .arg(dir.join(format!("{name}.png")))
        .status()
        .expect("import");
    assert!(status.success(), "screenshot failed");
}

/// Writes pictures of the list, the form and the completion list to
/// `LCMD_SHOT_DIR` (does nothing without it).
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn custom_columns_screenshots() {
    if std::env::var_os("LCMD_SHOT_DIR").is_none() {
        return;
    }
    let harness = Harness::new(
        "ceshots",
        &[
            column("kib", "KiB", "{size / 1024}"),
            column("mode", "Permissions", "{mode_string(entry[\"unix.mode\"])}"),
        ],
        &["custom:kib"],
    );
    for (width, size) in [(1100, "wide"), (360, "narrow")] {
        let window = harness.window();
        window.set_default_size(width, 800);
        for (scheme, mode) in [
            (adw::ColorScheme::ForceLight, "light"),
            (adw::ColorScheme::ForceDark, "dark"),
        ] {
            adw::StyleManager::default().set_color_scheme(scheme);
            let page = Page::open(&window);
            pump(Duration::from_millis(300));
            // A narrow window shows the sidebar first.
            if let Some(split) = page
                .root
                .ancestor(adw::NavigationSplitView::static_type())
                .and_downcast::<adw::NavigationSplitView>()
            {
                split.set_show_content(true);
            }
            pump(Duration::from_millis(500));
            // Only this group, found by the search of Preferences.
            let mut all = Vec::new();
            collect(&page.root.root().expect("root").upcast(), &mut all);
            all.iter()
                .filter_map(|widget| widget.downcast_ref::<gtk::SearchEntry>())
                .find(|search| search.placeholder_text().as_deref() == Some("Search settings"))
                .expect("search")
                .set_text("columns template");
            pump(Duration::from_millis(500));
            page.row(1).expect("row").grab_focus();
            shot(&format!("{size}-{mode}-list"));
            page.add();
            let form = Form::current(&window);
            form.title().set_text("Owner");
            form.template()
                .set_text("{entry[\"unix.uid\"]}: {stem(name)}");
            shot(&format!("{size}-{mode}-form"));
            form.template().set_text("{name +}");
            shot(&format!("{size}-{mode}-error"));
            form.template().set_text("");
            form.template().grab_focus();
            pump(Duration::from_millis(200));
            type_keys(&["Shift_L+braceleft", "Control_L+space"]);
            shot(&format!("{size}-{mode}-popup"));
            type_keys(&["e", "n", "t", "r", "y", "bracketleft", "Shift_L+quotedbl"]);
            shot(&format!("{size}-{mode}-keys"));
            type_keys(&["Escape"]);
            form.dialog.force_close();
            gone(&window);
        }
        window.destroy();
        pump(Duration::from_millis(300));
    }
}
