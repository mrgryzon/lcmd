//! GUI test of the shell picker on the Terminal page of Preferences. Ignored:
//! each GUI test runs in its own process on an isolated X11 display.

use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use gtk::prelude::*;
use lcmd_core::{AppState, ConfigStore, Location};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::window::{LcmdWindow, WindowOptions};

fn pump(duration: Duration) {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + duration;
    while std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn collect(root: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(root.clone());
    let mut child = root.first_child();
    while let Some(next) = child {
        child = next.next_sibling();
        collect(&next, out);
    }
}

fn labels(row: &adw::ComboRow) -> Vec<String> {
    let model = row.model().unwrap();
    (0..model.n_items())
        .map(|index| {
            model
                .item(index)
                .and_downcast::<gtk::StringObject>()
                .unwrap()
                .string()
                .to_string()
        })
        .collect()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn shell_picker_saves_listed_shells_other_and_default() {
    libadwaita::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let app = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.shellpicker")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let directory: PathBuf =
        std::env::temp_dir().join(format!("lcmd-shellpicker-{}", std::process::id()));
    std::fs::create_dir_all(directory.join("config")).unwrap();
    std::fs::create_dir_all(directory.join("files")).unwrap();
    // A command that is not an installed shell shows as "Other…" with its text.
    std::fs::write(
        directory.join("config").join("lcmd.toml"),
        "[terminal]\nshell = \"/opt/custom/shell -x\"\n",
    )
    .unwrap();
    let store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
    let config = store.config().clone();
    let window = LcmdWindow::new(
        &app,
        AppState::new(
            Location::local(directory.join("files")),
            Location::local(directory.join("files")),
        ),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config,
            config_store: Rc::new(RefCell::new(Some(store))),
        },
    );
    window.present();
    pump(Duration::from_millis(500));

    let (close, root) = crate::settings::test_open_page(&window, "terminal");
    pump(Duration::from_millis(600));
    let mut all = Vec::new();
    collect(&root, &mut all);
    let row = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::ComboRow>())
        .find(|row| row.title() == "Shell")
        .expect("shell row")
        .clone();
    let entry = all
        .iter()
        .filter_map(|widget| widget.downcast_ref::<adw::EntryRow>())
        .find(|row| row.title() == "Shell command")
        .expect("shell command entry")
        .clone();
    // An entry row emits `apply` only with its apply button: the text rows of
    // the terminal page must have it, or what is typed there is never saved.
    for title in [
        "Shell command",
        "Shell arguments (TOML array)",
        "Shell executable (overrides Shell)",
    ] {
        let text_row = all
            .iter()
            .filter_map(|widget| widget.downcast_ref::<adw::EntryRow>())
            .find(|row| row.title() == title)
            .unwrap_or_else(|| panic!("no {title:?} row"));
        assert!(
            text_row.shows_apply_button(),
            "{title:?} has no apply button"
        );
    }
    let labels = labels(&row);
    assert!(labels[0].starts_with("Default"), "{labels:?}");
    assert_eq!(labels.last().map(String::as_str), Some("Other…"));
    let installed = lcmd_core::shells::installed_shells();
    assert_eq!(labels.len(), installed.len() + 2, "{labels:?}");
    assert!(!installed.is_empty(), "the test image lists shells");

    let other = u32::try_from(labels.len() - 1).unwrap();
    assert_eq!(row.selected(), other, "unlisted command shows Other…");
    assert!(entry.is_visible());
    assert_eq!(entry.text(), "/opt/custom/shell -x");

    row.set_selected(1);
    pump(Duration::from_millis(300));
    assert_eq!(
        window.config_snapshot().terminal.shell,
        installed[0].command
    );
    assert!(!entry.is_visible());

    row.set_selected(other);
    pump(Duration::from_millis(300));
    assert!(entry.is_visible(), "Other… reveals the text entry");
    entry.set_text("/usr/local/bin/mysh");
    entry.emit_by_name::<()>("apply", &[]);
    pump(Duration::from_millis(300));
    assert_eq!(
        window.config_snapshot().terminal.shell,
        "/usr/local/bin/mysh"
    );
    let saved = crate::tests::test_input::config_files_text(&directory.join("config"));
    assert!(saved.contains("/usr/local/bin/mysh"), "{saved}");

    row.set_selected(0);
    pump(Duration::from_millis(300));
    assert_eq!(window.config_snapshot().terminal.shell, "");
    assert!(!entry.is_visible());
    close();
    let _ = std::fs::remove_dir_all(&directory);
}
