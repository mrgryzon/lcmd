//! GUI tests of rows that leave results lists because their files are gone:
//! in hidden tabs after lcmd's operations, and when a list comes on show or
//! its window becomes active after another program removed files.
//!
//! Each test is ignored and runs in its own process on an isolated X11 display.

use gtk::prelude::*;
use lcmd_core::{Location, Msg, Side};

use super::results_rows_tests::{Harness, pump};

/// What the rows of the left panel's tab `index` are, `..` left out.
fn rows_of(h: &Harness, index: usize) -> Vec<String> {
    let mut rows = h.window.with_state(|state| {
        state.panel(Side::Left).tabs[index]
            .listing
            .entries
            .iter()
            .filter_map(|entry| match &entry.location {
                Location::Local(path) => path
                    .strip_prefix(&h.left)
                    .ok()
                    .map(|path| path.display().to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
    });
    rows.sort();
    rows
}

/// A second tab, shown, in the folder `folder` of the left folder.
fn other_tab(h: &Harness, folder: &str) {
    h.window.dispatch(Msg::OpenTab);
    let folder = Location::local(h.left.join(folder));
    h.window.dispatch(Msg::Navigate(folder.clone()));
    h.wait("the other tab", &|| {
        h.window.location(Side::Left) == folder
            && h.window.with_state(|state| {
                matches!(
                    state.panel(Side::Left).active_tab().load,
                    lcmd_core::LoadState::Loaded { .. }
                )
            })
    });
    pump(1, &|| false);
}

fn show_first_tab(h: &Harness) {
    h.window.dispatch(Msg::SelectTab {
        side: Side::Left,
        index: 0,
    });
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_delete_of_lcmd_updates_the_results_of_a_hidden_tab() {
    let h = Harness::new("checkhiddenop");
    h.feed_search("top.txt");
    other_tab(&h, "one");
    h.trash("same.txt", "one/same.txt");
    h.wait("the hidden tab", &|| {
        rows_of(&h, 0) == ["top.txt", "two/same.txt"]
    });
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn rows_removed_by_another_program_leave_when_the_tab_is_shown() {
    let h = Harness::new("checkshown");
    h.feed_search("top.txt");
    other_tab(&h, "one");
    std::fs::remove_file(h.left.join("two/same.txt")).unwrap();
    pump(1, &|| false);
    // Nothing looks while the list is not shown.
    assert_eq!(rows_of(&h, 0).len(), 3);
    show_first_tab(&h);
    h.wait("the row to leave", &|| {
        h.rows(Side::Left).len() == 2 && rows_of(&h, 0) == ["one/same.txt", "top.txt"]
    });
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn rows_removed_by_another_program_leave_when_the_window_is_active_again() {
    let h = Harness::new("checkactive");
    h.feed_search("top.txt");
    h.wait("an active window", &|| h.window.is_active());
    pump(1, &|| false);
    std::fs::rename(h.left.join("top.txt"), h.left.join("moved.txt")).unwrap();
    pump(1, &|| false);
    assert_eq!(rows_of(&h, 0).len(), 3);
    ObjectExt::notify(&h.window, "is-active");
    h.wait("the row to leave", &|| {
        rows_of(&h, 0) == ["one/same.txt", "two/same.txt"]
    });
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_group_of_duplicates_that_lost_its_twin_leaves_when_shown() {
    let h = Harness::new("checktwins");
    h.window.operations().find_duplicates();
    let start = || {
        super::results_rows_tests::find(h.window.upcast_ref(), "duplicates-dialog-start")
            .and_downcast::<gtk::Button>()
    };
    h.wait("the dialog", &|| start().is_some());
    pump(1, &|| false);
    start().unwrap().emit_clicked();
    h.wait("the duplicates", &|| rows_of(&h, 0).len() == 2);
    other_tab(&h, "one");
    std::fs::remove_file(h.left.join("two/same.txt")).unwrap();
    show_first_tab(&h);
    h.wait("the group to leave", &|| {
        rows_of(&h, 0).is_empty() && h.rows(Side::Left).iter().all(|row| row == "..")
    });
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn disk_usage_drops_what_another_program_removed_when_shown() {
    use lcmd_core::disk_usage::{SizeMeasure, UsageOptions};
    let h = Harness::new("checkusage");
    crate::tools::usage_view::start_usage(
        &h.window,
        Side::Left,
        UsageOptions {
            measure: SizeMeasure::Apparent,
            ..UsageOptions::new(Location::local(&h.left))
        },
    );
    h.wait("the usage panel", &|| {
        crate::tools::usage_view::is_usage(&h.window.location(Side::Left))
            && !crate::tools::usage_view::scanning(&h.window, Side::Left)
            && rows_of(&h, 0) == ["one", "top.txt", "two"]
    });
    other_tab(&h, "one");
    std::fs::remove_file(h.left.join("top.txt")).unwrap();
    show_first_tab(&h);
    h.wait("the row to leave", &|| rows_of(&h, 0) == ["one", "two"]);
}
