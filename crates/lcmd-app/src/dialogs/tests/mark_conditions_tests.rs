//! GUI tests of the conditions of the select / unselect dialog (size, date,
//! attributes, remembered). Ignored: each must run in its own process on an
//! isolated X11 display (see `places_tests`).

use std::path::Path;
use std::time::{Duration, SystemTime};

use gtk::prelude::*;
use lcmd_core::{ConfigStore, Msg, Side, Tri};

use super::pattern_tests::Harness;
use crate::places::gui_tests::places_tests::screenshot;

const DAY: u64 = 86_400;

fn set_file(work: &Path, name: &str, size: usize, modified: SystemTime) {
    let path = work.join(name);
    std::fs::write(&path, vec![b'x'; size]).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
}

fn days_ago(days: u64) -> SystemTime {
    SystemTime::now() - Duration::from_secs(days * DAY)
}

/// Fixed instants: noon UTC of a day, and the minute before 2020.
fn utc(seconds: u64) -> SystemTime {
    std::time::UNIX_EPOCH + Duration::from_secs(seconds)
}

/// The fixture files, written before the window lists the folder. The
/// fixture's own files are removed so that only these (and `sub`) are left.
fn fixture(work: &Path) {
    for entry in std::fs::read_dir(work).unwrap().flatten() {
        if entry.path().is_file() {
            std::fs::remove_file(entry.path()).unwrap();
        }
    }
    set_file(work, "a_small_new.txt", 10, days_ago(1));
    set_file(work, "b_big_new.txt", 5000, days_ago(2));
    set_file(work, "c_mid_2020.txt", 2000, utc(1_583_841_600)); // 2020-03-10 12:00
    set_file(work, "d_big_2020.log", 9000, utc(1_584_705_600)); // 2020-03-20 12:00
    set_file(work, "e_big_2019.txt", 9000, utc(1_577_836_740)); // 2019-12-31 23:59
    set_file(work, "run.bat", 10, days_ago(3));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(work.join("run.bat"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }
}

/// Opens the dialog with the pattern `*`.
fn open_all(h: &Harness, key: &str) {
    h.open(key).set_text("*");
}

fn text(h: &Harness, name: &str, value: &str) {
    h.get::<gtk::Entry>(name).set_text(value);
}

fn choose(h: &Harness, name: &str, index: u32) {
    h.get::<gtk::DropDown>(name).set_selected(index);
}

fn apply(h: &Harness) {
    let button = h.get::<gtk::Button>("pattern-apply");
    assert!(button.is_sensitive(), "the dialog accepts these conditions");
    button.emit_clicked();
    h.wait("dialog closed", &|| h.closed());
}

fn preview(h: &Harness) -> String {
    h.get::<gtk::Label>("pattern-preview").label().to_string()
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn conditions_mark_by_size_and_date_unmark_by_attribute_and_are_remembered() {
    let h = Harness::with_setup("markconditions", fixture);
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));

    // The simple case is unchanged: the pattern and Enter, the section closed.
    let entry = h.open("KP_Add");
    assert!(!h.get::<gtk::Expander>("mark-more").is_expanded());
    entry.set_text("*.log");
    h.press(&["Return"]);
    h.wait("dialog closed", &|| h.closed());
    assert_eq!(h.marked(), ["d_big_2020.log"]);
    h.window.dispatch(Msg::ClearMarks);

    // Size: at least 1 KiB. The folder has no calculated size and is left out.
    open_all(&h, "KP_Add");
    h.get::<gtk::Expander>("mark-more").set_expanded(true);
    text(&h, "mark-min-size", "1k");
    assert!(preview(&h).contains("Matches 4 of"), "{}", preview(&h));
    screenshot("mark-conditions-light");
    let dark = libadwaita::StyleManager::default();
    dark.set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("mark-conditions-dark");
    dark.set_color_scheme(libadwaita::ColorScheme::Default);
    apply(&h);
    assert_eq!(
        h.marked(),
        [
            "b_big_new.txt",
            "c_mid_2020.txt",
            "d_big_2020.log",
            "e_big_2019.txt"
        ]
    );
    h.window.dispatch(Msg::ClearMarks);

    // A date range: March 2020 (the file of 2019-12-31 is outside).
    open_all(&h, "KP_Add");
    assert!(
        h.get::<gtk::Expander>("mark-more").is_expanded(),
        "conditions in force are shown"
    );
    assert_eq!(h.get::<gtk::Entry>("mark-min-size").text(), "1k");
    text(&h, "mark-min-size", "");
    text(&h, "mark-min-date", "2020-03-01");
    text(&h, "mark-max-date", "2020-03-31");
    apply(&h);
    assert_eq!(h.marked(), ["c_mid_2020.txt", "d_big_2020.log"]);

    // In the last 7 days adds to the marks; a bad value blocks the dialog.
    open_all(&h, "KP_Add");
    h.get::<gtk::Button>("mark-reset").emit_clicked();
    assert!(h.get::<gtk::Entry>("mark-min-date").text().is_empty());
    text(&h, "mark-last-days", "x");
    assert!(h.get::<gtk::Label>("pattern-error").is_visible());
    assert!(!h.get::<gtk::Button>("pattern-apply").is_sensitive());
    text(&h, "mark-last-days", "7");
    assert_eq!(h.get::<gtk::Entry>("mark-last-days").text(), "7");
    assert!(!h.get::<gtk::Label>("pattern-error").is_visible());
    apply(&h);
    assert_eq!(
        h.marked(),
        [
            "a_small_new.txt",
            "b_big_new.txt",
            "c_mid_2020.txt",
            "d_big_2020.log",
            "run.bat",
            "sub"
        ]
    );

    // Unselect by an attribute: executable files (the folder `sub` changed
    // lately too, so it is marked as well).
    open_all(&h, "KP_Subtract");
    h.get::<gtk::Button>("mark-reset").emit_clicked();
    choose(&h, "mark-executable", Tri::Yes.index());
    apply(&h);
    assert_eq!(
        h.marked(),
        [
            "a_small_new.txt",
            "b_big_new.txt",
            "c_mid_2020.txt",
            "d_big_2020.log",
            "sub"
        ]
    );
    // Unselect folders only.
    open_all(&h, "KP_Subtract");
    h.get::<gtk::Button>("mark-reset").emit_clicked();
    choose(&h, "mark-kind", 2);
    assert!(preview(&h).contains("Matches 1 of"), "{}", preview(&h));
    apply(&h);
    assert_eq!(h.marked().len(), 4);

    // The last conditions come back after the dialog is reopened, and from the
    // state file after a restart.
    assert_eq!(
        h.window.config_snapshot().mark_conditions.kind,
        lcmd_core::MarkKind::Folders
    );
    open_all(&h, "KP_Add");
    assert!(h.get::<gtk::Expander>("mark-more").is_expanded());
    assert_eq!(h.get::<gtk::DropDown>("mark-kind").selected(), 2);
    h.get::<gtk::Button>("pattern-apply").emit_clicked();
    h.wait("dialog closed", &|| h.closed());
    let reloaded = ConfigStore::open(Some(&h.directory.join("config"))).unwrap();
    assert_eq!(
        reloaded.config().mark_conditions.kind,
        lcmd_core::MarkKind::Folders
    );
    assert!(
        std::fs::read_to_string(h.directory.join("config").join("state.toml"))
            .unwrap()
            .contains("[mark_conditions]")
    );
}
