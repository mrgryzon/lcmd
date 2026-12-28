//! GUI tests of "Save file list…" and "Copy file list…". Ignored: each must run in
//! its own process on an isolated X11 display (see `places_tests`).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::file_list::Format;
use lcmd_core::{Msg, Side};
use libadwaita::prelude::*;

use crate::dialogs::gui_tests::pattern_tests::Harness;
use crate::places::gui_tests::places_tests::screenshot;
use crate::tools::file_list_ui::TEST_TARGET;

/// A name that needs CSV quoting and a folder with a nested one.
fn fixture(work: &Path) {
    std::fs::write(work.join("a,b \"q\".txt"), "twelve bytes").unwrap();
    std::fs::create_dir_all(work.join("sub/inner")).unwrap();
    std::fs::write(work.join("sub/top.txt"), "t").unwrap();
    std::fs::write(work.join("sub/inner/deep.txt"), "dd").unwrap();
}

fn mark(h: &Harness, names: &[&str]) {
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    let state = h.window.state_snapshot();
    for entry in state.panel(Side::Left).active_tab().visible_entries() {
        if names.iter().any(|name| entry.name == *name) {
            h.window.dispatch(Msg::ToggleMarkEntry(entry.key()));
        }
    }
}

fn open(h: &Harness, action: &str) {
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    gio::prelude::ActionGroupExt::activate_action(&h.window, action, None);
    h.wait("the dialog", &|| h.find("file-list-ok").is_some());
    Harness::pump(std::time::Duration::from_millis(300));
}

fn choose(h: &Harness, name: &str, index: u32) {
    h.get::<libadwaita::ComboRow>(name).set_selected(index);
}

fn selected_text(h: &Harness, name: &str) -> String {
    h.get::<libadwaita::ComboRow>(name)
        .selected_item()
        .and_downcast::<gtk::StringObject>()
        .map(|item| item.string().to_string())
        .unwrap_or_default()
}

fn column(h: &Harness, id: &str, on: bool) {
    h.get::<libadwaita::SwitchRow>(&format!("file-list-column-{id}"))
        .set_active(on);
}

fn confirm(h: &Harness) {
    let ok = h.get::<gtk::Button>("file-list-ok");
    assert!(ok.is_sensitive());
    ok.emit_clicked();
    h.wait("the dialog closed", &|| h.find("file-list-ok").is_none());
}

/// The clipboard text once it contains `expect`.
fn clipboard_text(h: &Harness, expect: &str) -> String {
    let display = gtk::gdk::Display::default().unwrap();
    let found = Rc::new(RefCell::new(String::new()));
    h.wait("the list on the clipboard", &|| {
        let sink = Rc::clone(&found);
        display
            .clipboard()
            .read_text_async(None::<&gio::Cancellable>, move |text| {
                *sink.borrow_mut() = text
                    .ok()
                    .flatten()
                    .map(|text| text.to_string())
                    .unwrap_or_default();
            });
        Harness::pump(std::time::Duration::from_millis(100));
        found.borrow().contains(expect)
    });
    found.borrow().clone()
}

fn target(h: &Harness, name: &str) -> PathBuf {
    let path = h.directory.join(name);
    TEST_TARGET.with(|target| *target.borrow_mut() = Some(path.clone()));
    path
}

/// Parses the CSV of the export (RFC 4180, CRLF).
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut records = Vec::new();
    let (mut record, mut field, mut quoted) = (Vec::new(), String::new(), false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            (true, '"') => quoted = false,
            (false, '"') => quoted = true,
            (false, ',') => record.push(std::mem::take(&mut field)),
            (false, '\r') => {}
            (false, '\n') => {
                record.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut record));
            }
            (_, other) => field.push(other),
        }
    }
    records
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn saving_the_marked_files_as_csv_writes_quoted_rows_and_remembers_the_choices() {
    let h = Harness::with_setup("filelistcsv", fixture);
    mark(&h, &["a,b \"q\".txt", "file1.txt", "sub"]);
    let path = target(&h, "marked.csv");
    open(&h, "save-file-list");
    assert_eq!(
        selected_text(&h, "file-list-items"),
        "Marked items",
        "the marked items are the default"
    );
    screenshot("file-list-dialog-light");
    let style = libadwaita::StyleManager::default();
    style.set_color_scheme(libadwaita::ColorScheme::ForceDark);
    screenshot("file-list-dialog-dark");
    style.set_color_scheme(libadwaita::ColorScheme::Default);
    choose(&h, "file-list-format", 2);
    column(&h, "attributes", true);
    confirm(&h);
    // The write is asynchronous: wait until it is complete.
    h.wait("the whole file", &|| {
        std::fs::read_to_string(&path).is_ok_and(|text| text.ends_with("\r\n"))
    });

    let rows = parse_csv(&std::fs::read_to_string(&path).unwrap());
    assert_eq!(
        rows[0],
        ["Name", "Size", "Modified", "Attributes"],
        "{rows:?}"
    );
    let names: Vec<&str> = rows[1..].iter().map(|row| row[0].as_str()).collect();
    assert_eq!(names.len(), 3, "{rows:?}");
    for name in ["a,b \"q\".txt", "file1.txt", "sub"] {
        assert!(names.contains(&name), "{name} in {names:?}");
    }
    let quoted = rows.iter().find(|row| row[0] == "a,b \"q\".txt").unwrap();
    assert_eq!(quoted[1], "12");
    let modified = &quoted[2];
    assert!(
        modified.len() == 25
            && modified.as_bytes()[10] == b'T'
            && (modified.as_bytes()[19] == b'+' || modified.as_bytes()[19] == b'-'),
        "ISO 8601 with an offset: {modified}"
    );
    assert!(quoted[3].starts_with("-rw"), "{quoted:?}");
    let folder = rows.iter().find(|row| row[0] == "sub").unwrap();
    assert_eq!(folder[1], "", "a folder has no size until calculated");
    assert!(folder[3].starts_with('d'));

    let config = h.window.config_snapshot().file_list;
    assert_eq!(config.format, Format::Csv);
    assert!(config.columns.contains(&"attributes".to_owned()));
    TEST_TARGET.with(|target| *target.borrow_mut() = None);
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn copying_without_marks_lists_the_whole_folder_one_name_per_line() {
    let h = Harness::with_setup("filelistcopy", fixture);
    open(&h, "copy-file-list");
    assert_eq!(
        selected_text(&h, "file-list-items"),
        "Whole folder",
        "no marks: the folder is the default"
    );
    choose(&h, "file-list-format", 1);
    assert!(
        !h.get::<libadwaita::SwitchRow>("file-list-header")
            .is_sensitive(),
        "one item per line has no header"
    );
    confirm(&h);
    let text = clipboard_text(&h, "other.md");
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.contains(&"a,b \"q\".txt"), "{lines:?}");
    assert!(lines.contains(&"sub"), "{lines:?}");
    assert!(lines.contains(&"file22.txt"), "{lines:?}");
    assert!(!lines.contains(&".."));
    assert!(!lines.contains(&"Name"), "no header row: {lines:?}");
    assert!(lines.iter().all(|line| !line.contains("deep.txt")));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn subfolders_are_listed_with_their_full_paths() {
    let h = Harness::with_setup("filelistdeep", fixture);
    open(&h, "copy-file-list");
    h.get::<libadwaita::SwitchRow>("file-list-subfolders")
        .set_active(true);
    choose(&h, "file-list-format", 1);
    column(&h, "name", false);
    column(&h, "path", true);
    confirm(&h);
    let text = clipboard_text(&h, "deep.txt");
    let work = h.directory.join("work");
    let lines: Vec<&str> = text.lines().collect();
    let position = |relative: &str| {
        lines
            .iter()
            .position(|line| Path::new(line) == work.join(relative))
            .unwrap_or_else(|| panic!("{relative} in {lines:?}"))
    };
    // A folder is followed by its contents, in name order.
    let (sub, inner, deep, top) = (
        position("sub"),
        position("sub/inner"),
        position("sub/inner/deep.txt"),
        position("sub/top.txt"),
    );
    assert!(sub < inner && inner < deep && deep < top, "{lines:?}");
    assert!(lines.contains(&work.join("other.md").to_str().unwrap()));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn the_button_waits_for_a_column() {
    let h = Harness::with_setup("filelistcolumns", fixture);
    open(&h, "copy-file-list");
    for id in ["name", "size", "modified"] {
        column(&h, id, false);
    }
    assert!(!h.get::<gtk::Button>("file-list-ok").is_sensitive());
    column(&h, "name", true);
    assert!(h.get::<gtk::Button>("file-list-ok").is_sensitive());
    h.get::<gtk::Button>("file-list-cancel").emit_clicked();
    h.wait("the dialog closed", &|| h.find("file-list-ok").is_none());
}

/// Windows showed an empty "Save as type" without a type in the chooser.
#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn the_save_chooser_names_the_type_of_the_file() {
    gtk::init().unwrap();
    for format in Format::ALL {
        let chooser = crate::tools::file_list_ui::save_chooser(format);
        let filter = chooser.default_filter().expect("a type of file");
        assert_eq!(chooser.filters().unwrap().n_items(), 1);
        let file = gio::FileInfo::new();
        file.set_display_name(format.default_file_name());
        assert!(filter.match_(&file), "{format:?}");
    }
}
