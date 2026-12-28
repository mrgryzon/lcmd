//! GUI tests of the archive types of plugins that write: the Pack dialog
//! offers what a type can do, and an archive is changed inside with the keys of
//! any folder. Ignored: each runs in its own process on an isolated X11 display.

use std::time::Duration;

use adw::prelude::*;
use lcmd_core::location::ArchivePath;
use lcmd_core::{Encryption, Location, Msg, Side};
use libadwaita as adw;

use super::plugins_tests::{
    Harness, ID, NAME, PluginsPage, answer, install, pump, pump_until, widgets,
};
use crate::places::gui_tests::places_tests::screenshot;
use crate::window::LcmdWindow;

fn install_writers() {
    install(
        ID,
        &format!(
            "id = \"{ID}\"\nname = \"{NAME}\"\nversion = \"1.0\"\nprotocol = 1\n\
             [program]\ninterpreter = \"python3\"\nfile = \"test_plugin.py\"\n\
             [[provides]]\nkind = \"metadata\"\nid = \"facts\"\nname = \"Facts\"\n\
             suffixes = [\".facts\"]\n[[provides.fields]]\nid = \"text\"\n\
             label = \"Text\"\ntype = \"text\"\n\
             [[provides]]\nkind = \"filesystem\"\nscheme = \"own\"\nlabel = \"Own\"\n\
             [[provides]]\nkind = \"archive\"\ntype = \"write\"\nlabel = \"Writable box\"\n\
             suffixes = [\".wbox\"]\nencrypts = true\nlevels = [0, 9, 5]\n\
             can = [\"create\", \"add\", \"delete\", \"rename\"]\n\
             [[provides]]\nkind = \"archive\"\ntype = \"plain\"\nlabel = \"Plain box\"\n\
             suffixes = [\".plainbox\"]\ncan = [\"create\"]\n\
             [[provides]]\nkind = \"archive\"\ntype = \"grow\"\nlabel = \"Growing box\"\n\
             suffixes = [\".growbox\"]\ncan = [\"add\"]\n"
        ),
        &[
            (
                "test_plugin.py",
                include_str!("../../../../lcmd-plugin/tests/python/test_plugin.py"),
            ),
            (
                "lcmd_plugin.py",
                include_str!("../../../../../plugins/python/lcmd_plugin.py"),
            ),
        ],
    );
}

/// A window with the plugin on and the files `one.txt` and `two.txt`.
fn started(name: &str) -> (Harness, LcmdWindow) {
    install_writers();
    let harness = Harness::new(name);
    for file in ["one.txt", "two.txt"] {
        std::fs::write(harness.directory.join("files").join(file), file).unwrap();
    }
    let window = harness.window();
    let page = PluginsPage::open(&window);
    page.switch(NAME).set_active(true);
    answer(&window, "on");
    (page.close)();
    pump(Duration::from_millis(400));
    (harness, window)
}

fn names(window: &LcmdWindow, side: Side) -> Vec<String> {
    let mut names: Vec<String> = window
        .panel(side)
        .entries()
        .iter()
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn select(window: &LcmdWindow, side: Side, name: &str) {
    window.dispatch(Msg::SwitchActiveTo(side));
    let panel = window.panel(side);
    panel.view().grab_focus();
    pump(Duration::from_millis(200));
    let row = || {
        (0..panel.selection().n_items()).find(|&index| {
            panel
                .selection()
                .item(index)
                .and_downcast::<crate::panel::EntryObject>()
                .is_some_and(|row| row.name() == name)
        })
    };
    pump_until(name, || row().is_some());
    panel.selection().set_selected(row().unwrap());
    pump(Duration::from_millis(200));
}

fn press(keys: &[&str]) {
    let status = crate::tests::test_input::command("send_keys")
        .args(keys)
        .status()
        .unwrap();
    assert!(status.success(), "key injection failed");
    pump(Duration::from_millis(300));
}

fn enabled(window: &LcmdWindow, action: &str) -> bool {
    window
        .lookup_action(action)
        .unwrap_or_else(|| panic!("no action {action}"))
        .is_enabled()
}

fn jobs_done(window: &LcmdWindow) {
    pump_until("the jobs", || window.operations().test_jobs_idle());
}

fn form(window: &LcmdWindow) -> adw::Dialog {
    pump_until("the dialog", || window.operations().test_has_form());
    pump(Duration::from_millis(500));
    window.operations().test_form().unwrap()
}

/// A widget of `dialog` by its name.
#[track_caller]
fn get<T: IsA<gtk::Widget>>(dialog: &adw::Dialog, name: &str) -> T {
    widgets::<T>(dialog)
        .into_iter()
        .find(|widget| widget.widget_name() == name)
        .unwrap_or_else(|| panic!("no widget {name}"))
}

fn choose(dialog: &adw::Dialog, label: &str) {
    let formats = get::<gtk::DropDown>(dialog, "pack-format");
    let model = formats.model().and_downcast::<gtk::StringList>().unwrap();
    let index = (0..model.n_items())
        .find(|&index| model.string(index).is_some_and(|text| text == label))
        .unwrap_or_else(|| panic!("no format {label}"));
    formats.set_selected(index);
    pump(Duration::from_millis(200));
}

fn inside(harness: &Harness, name: &str) -> Location {
    Location::Archive {
        container: Box::new(Location::local(harness.directory.join("files").join(name))),
        inner: ArchivePath("".into()),
    }
}

fn show(harness: &Harness, window: &LcmdWindow, side: Side, name: &str) {
    window.dispatch(Msg::SwitchActiveTo(side));
    window.dispatch(Msg::Navigate(inside(harness, name)));
    pump_until("the archive", || {
        window.location(side) == inside(harness, name)
            && !window.is_loading()
            && window.panel_fs_info(side).is_some()
    });
    pump(Duration::from_millis(300));
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn the_pack_dialog_offers_the_types_of_plugins() {
    let (harness, window) = started("plugins-pack");
    let files = harness.directory.join("files");
    let operations = window.operations();
    select(&window, Side::Left, "one.txt");
    operations.pack();
    let dialog = form(&window);
    let formats = get::<gtk::DropDown>(&dialog, "pack-format");
    let model = formats.model().and_downcast::<gtk::StringList>().unwrap();
    let labels: Vec<_> = (0..model.n_items())
        .filter_map(|index| model.string(index))
        .collect();
    assert!(!labels.iter().any(|label| label == "Growing box"));

    let shown = |name: &str| get::<gtk::Box>(&dialog, name).is_visible();
    choose(&dialog, "Plain box");
    let path = get::<gtk::Entry>(&dialog, "pack-path");
    assert!(path.text().ends_with("one.plainbox"), "{}", path.text());
    assert!(!shown("pack-row-level") && !shown("pack-row-encryption"));
    assert!(!shown("pack-row-volumes") && !shown("pack-row-solid"));

    choose(&dialog, "Writable box");
    assert!(path.text().ends_with("one.wbox"), "{}", path.text());
    assert!(shown("pack-row-level") && shown("pack-row-encryption"));
    assert!(!get::<gtk::DropDown>(&dialog, "pack-level-preset").is_visible());
    let level = get::<gtk::SpinButton>(&dialog, "pack-level");
    assert_eq!((level.value_as_int(), level.range()), (5, (0.0, 9.0)));
    level.set_value(7.0);
    assert!(!shown("pack-row-password"));
    get::<gtk::DropDown>(&dialog, "pack-encryption").set_selected(1);
    assert!(shown("pack-row-password") && shown("pack-row-confirm"));
    assert!(!get::<gtk::Label>(&dialog, "pack-zipcrypto-warning").is_visible());
    screenshot("pack-plugin");
    let submit = get::<gtk::Button>(&dialog, "pack-submit");
    submit.emit_clicked();
    let error = get::<gtk::Label>(&dialog, "pack-error");
    assert!(error.is_visible(), "a password is needed");
    get::<gtk::PasswordEntry>(&dialog, "pack-password").set_text("zażółć");
    get::<gtk::PasswordEntry>(&dialog, "pack-confirm").set_text("zażółć");
    submit.emit_clicked();
    // The target is checked off the main thread: the job is there once the
    // box has closed.
    pump_until("the dialog to close", || !dialog.is_mapped());
    jobs_done(&window);
    let text = std::fs::read_to_string(files.join("one.wbox")).unwrap();
    for part in ["one.txt", "\"level\": 7", "\"encrypted\": true"] {
        assert!(text.contains(part), "{part} is not in {text}");
    }
    let config = window.config_snapshot().pack;
    assert_eq!(config.format, format!("archive/plugin/{ID}/write"));
    let prefs = &config.formats[&config.format];
    assert_eq!((prefs.level, prefs.encryption), (Some(7), Encryption::Own));

    // Remembered; with the plugin off it is ZIP again.
    select(&window, Side::Left, "two.txt");
    operations.pack();
    let dialog = form(&window);
    let path = get::<gtk::Entry>(&dialog, "pack-path");
    assert!(path.text().ends_with("two.wbox"), "{}", path.text());
    assert_eq!(
        get::<gtk::PasswordEntry>(&dialog, "pack-password").text(),
        ""
    );
    dialog.close();
    pump(Duration::from_millis(400));
    let page = PluginsPage::open(&window);
    page.switch(NAME).set_active(false);
    pump(Duration::from_millis(500));
    (page.close)();
    pump(Duration::from_millis(400));
    select(&window, Side::Left, "two.txt");
    operations.pack();
    let dialog = form(&window);
    let path = get::<gtk::Entry>(&dialog, "pack-path");
    assert!(path.text().ends_with("two.zip"), "{}", path.text());
}

#[test]
#[ignore = "GUI test; run in its own process on an isolated display"]
fn an_archive_of_a_plugin_is_changed_with_the_usual_keys() {
    const EMPTY: &str = r#"{"members":[],"data":{}}"#;
    let (harness, window) = started("plugins-change");
    let files = harness.directory.join("files");
    for name in ["a.wbox", "b.growbox", "c.plainbox"] {
        std::fs::write(files.join(name), EMPTY).unwrap();
    }
    let right = Side::Right;
    show(&harness, &window, right, "a.wbox");

    // F5 copies a file into it.
    select(&window, Side::Left, "one.txt");
    assert!(enabled(&window, "copy") && !enabled(&window, "move"));
    press(&["F5"]);
    pump_until("the copy", || {
        names(&window, right).contains(&"one.txt".into())
    });
    jobs_done(&window);

    // F7 creates a folder, F2 renames, F8 deletes.
    select(&window, right, "one.txt");
    for action in ["mkdir", "new-file", "rename", "delete", "copy"] {
        assert!(enabled(&window, action), "{action}");
    }
    press(&["F7"]);
    let dialog = form(&window);
    widgets::<gtk::Entry>(&dialog)[0].set_text("Zażółć");
    press(&["Return"]);
    pump_until("the folder", || {
        names(&window, right).contains(&"Zażółć".into())
    });
    jobs_done(&window);
    pump(Duration::from_millis(300));
    select(&window, right, "one.txt");
    press(&["F2"]);
    pump_until("the name editor", || {
        window.panel(right).editing_name_cell().is_some()
    });
    let editor = window.panel(right).editing_name_cell().unwrap();
    editor.set_text("renamed.txt");
    press(&["Return"]);
    pump_until("the new name", || {
        names(&window, right).contains(&"renamed.txt".into())
    });
    jobs_done(&window);
    pump(Duration::from_millis(300));
    select(&window, right, "Zażółć");
    press(&["F8"]);
    pump_until("the question", || window.operations().test_has_alert());
    window.operations().test_confirm_delete();
    pump_until("the deletion", || {
        !names(&window, right).contains(&"Zażółć".into())
    });
    jobs_done(&window);
    let text = std::fs::read_to_string(files.join("a.wbox")).unwrap();
    assert!(
        text.contains("renamed.txt") && !text.contains("Za"),
        "{text}"
    );
    assert!(names(&window, right).contains(&"renamed.txt".into()));

    // Only what the manifest says, with the reason.
    let reason = |action: &str| window.action_denial(action).map(|denial| denial.reason);
    show(&harness, &window, right, "b.growbox");
    assert!(enabled(&window, "mkdir") && !enabled(&window, "delete"));
    let text = reason("rename").unwrap();
    assert!(
        text.contains("Growing box") && text.contains("renaming"),
        "{text}"
    );
    let text = reason("delete").unwrap();
    assert!(
        text.contains("Growing box") && text.contains("deleting"),
        "{text}"
    );
    show(&harness, &window, right, "c.plainbox");
    for action in ["mkdir", "delete", "rename"] {
        let text = reason(action).unwrap();
        assert!(text.contains("read-only"), "{action}: {text}");
    }
    window.dispatch(Msg::SwitchActiveTo(Side::Left));
    pump(Duration::from_millis(200));
    assert!(!enabled(&window, "copy"), "into a read-only type");
}
