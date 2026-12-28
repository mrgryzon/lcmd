//! GUI test of a start whose saved folders are gone.
//!
//! Ignored: it must run in its own process on an isolated X11 display.

use std::cell::Cell;

use gtk::prelude::*;
use lcmd_core::{
    Location, Msg, SessionLocation, SessionStore, SessionTab, Side, location::ArchivePath,
};

use super::quit_tests::{act, folders, show, start};
use crate::window::LcmdWindow;

fn toasts(window: &LcmdWindow) -> Vec<String> {
    fn collect(widget: &gtk::Widget, inside: bool, found: &mut Vec<String>) {
        let inside = inside || widget.css_name() == "toast";
        if inside && let Some(label) = widget.downcast_ref::<gtk::Label>() {
            found.push(label.text().to_string());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            collect(&current, inside, found);
            child = current.next_sibling();
        }
    }
    let mut found = Vec::new();
    collect(window.upcast_ref(), false, &mut found);
    found
}

/// The folders of the tabs of a panel.
fn tabs(window: &LcmdWindow, side: Side) -> Vec<Location> {
    window.with_state(|state| {
        state
            .panel(side)
            .tabs
            .iter()
            .map(|tab| tab.location.clone())
            .collect()
    })
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn a_start_shows_the_nearest_folder_of_the_gone_ones_and_says_so_once() {
    let root = folders("saved-gone");
    std::fs::create_dir_all(root.join("one/deep/deeper")).unwrap();
    start(&root, {
        let root = root.clone();
        let step = Cell::new(0);
        move |windows| {
            step.set(step.get() + 1);
            if step.get() == 1 {
                show(windows, &root, &["one/deep/deeper"]);
                show(windows, &root, &["one/deep"]);
                let window = &windows[0];
                window.dispatch(Msg::SwitchActiveTo(Side::Right));
                window.dispatch(Msg::OpenTabAt(Location::local(root.join("two"))));
                return false;
            }
            act(&windows[0], "quit");
            true
        }
    });
    // An archive whose file is gone, in a background tab of the left panel.
    let mut store = SessionStore::open(Some(&root.join("config"))).unwrap();
    store.session_mut().windows[0].panels[0]
        .tabs
        .push(SessionTab {
            location: SessionLocation::from_location(&Location::Archive {
                container: Box::new(Location::local(root.join("three/gone.zip"))),
                inner: ArchivePath("inside".into()),
            }),
            ..SessionTab::default()
        });
    store.save().unwrap();
    std::fs::remove_dir_all(root.join("one/deep")).unwrap();
    std::fs::remove_dir_all(root.join("two")).unwrap();

    start(&root, {
        let root = root.clone();
        let ticks = Cell::new(0);
        move |windows| {
            let window = &windows[0];
            let mut said = toasts(window);
            said.retain(|text| !text.is_empty());
            if !said.iter().any(|text| text.contains("no longer exist")) {
                return false;
            }
            // Long enough for a second notice to show up.
            ticks.set(ticks.get() + 1);
            if ticks.get() < 15 {
                return false;
            }
            let left = tabs(window, Side::Left);
            assert_eq!(
                left[1..],
                [
                    Location::local(root.join("one")),
                    Location::local(root.join("one")),
                    Location::local(root.join("three")),
                ]
            );
            assert_eq!(
                tabs(window, Side::Right).last(),
                Some(&Location::local(&root))
            );
            assert_eq!(said, ["4 folders no longer exist"]);
            // Going back does not lead to a gone folder.
            window.with_state(|state| {
                let tab = state.panel(Side::Right).active_tab();
                assert!(
                    tab.history
                        .back_entries()
                        .all(|entry| *entry != Location::local(root.join("two")))
                );
            });
            act(window, "quit");
            true
        }
    });
    let _ = std::fs::remove_dir_all(&root);
}
