//! "Compare by content": the side-by-side compare view of the Synchronize
//! window, opened for one pair of files without a synchronization.
//!
//! The view needs a list row to compare (`State::items`), the list widgets of
//! the Synchronize window and its action group; this builds the same window
//! from the same UI file, but fills the list with the single pair and shows
//! only the compare page. The list and its options stay hidden; Back and Esc
//! close the window (or the in-window page) instead of returning to the list.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::n_;
use lcmd_core::{DiffItem, DiffStatus, Entry, SyncAction, SyncOptions};

use super::{State, compare_view, selection, widget};
use crate::i18n::gettext;
use crate::window::LcmdWindow;

/// Id of the in-window page.
const PAGE_ID: &str = "compare-files";

/// The row the compare view works on: the two files, side by side.
fn pair_item(left: &Entry, right: &Entry) -> DiffItem {
    let left_name = left.name.to_string_lossy();
    let right_name = right.name.to_string_lossy();
    let title = if left_name == right_name {
        left_name.into_owned()
    } else {
        format!("{left_name} \u{2194} {right_name}")
    };
    DiffItem {
        rel_path: title.into(),
        right_path: None,
        clash: None,
        left: Some(left.clone()),
        right: Some(right.clone()),
        status: DiffStatus::Different,
        action: SyncAction::Skip,
        left_via_link: false,
        right_via_link: false,
    }
}

/// Opens the compare view for `left` and `right` (two files).
pub fn open_pair(parent: &LcmdWindow, left: &Entry, right: &Entry) {
    let inline =
        crate::window::inline_host::inline_wanted(parent.config_snapshot().tool_windows.sync);
    if inline && crate::window::inline_host::is_active(parent, PAGE_ID) {
        crate::window::inline_host::focus_page(parent, PAGE_ID);
        return;
    }
    let builder = gtk::Builder::from_resource("/io/github/mrgryzon/lcmd/ui/generated/sync.ui");
    let window: gtk::Window = widget(&builder, "sync_window");
    window.set_title(Some(&gettext("Compare by content")));
    let host: gtk::Widget = if inline {
        let Some(content) = crate::window::inline_host::take_content(&window) else {
            return;
        };
        content
    } else {
        window.set_transient_for(Some(parent));
        window.clone().upcast()
    };
    let close_host: Rc<dyn Fn()> = if inline {
        let parent = parent.downgrade();
        Rc::new(move || {
            if let Some(parent) = parent.upgrade() {
                crate::window::inline_host::request_close(&parent, PAGE_ID);
            }
        })
    } else {
        let window = window.downgrade();
        Rc::new(move || {
            if let Some(window) = window.upgrade() {
                window.close();
            }
        })
    };

    let state = Rc::new(RefCell::new(State {
        items: vec![pair_item(left, right)],
        row_options: Some(SyncOptions {
            recursive: false,
            ..SyncOptions::default()
        }),
        ..State::default()
    }));
    let results = super::results::Results::new(&widget(&builder, "rows"), &state);
    let ui = selection::install(
        &host,
        &state,
        &results,
        &widget(&builder, "summary"),
        &widget(&builder, "synchronize"),
        &widget(&builder, "status"),
    );
    let view = compare_view::install(
        &host,
        &widget(&builder, "stack"),
        &ui,
        &widget(&builder, "status"),
        parent.registry(),
    );
    view.open_alone(close_host);

    show(parent, &window, &host, inline, view);
}

/// Puts the view on screen: a page of the main window, or a window of its own.
fn show(
    parent: &LcmdWindow,
    window: &gtk::Window,
    host: &gtk::Widget,
    inline: bool,
    view: compare_view::Compare,
) {
    if inline {
        let confirm_close: crate::window::inline_host::ConfirmClose = {
            let view = view.clone();
            Rc::new(move |proceed| {
                if view.close_needs_answer() {
                    view.close_request(proceed);
                } else {
                    proceed();
                }
            })
        };
        crate::window::inline_host::push(
            parent,
            crate::window::inline_host::InlinePage {
                id: PAGE_ID,
                name: n_!("Compare"),
                title: crate::window::inline_host::PageTitle::simple(&gettext(
                    "Compare by content",
                )),
                content: host.clone(),
                on_close: Rc::new(|| {}),
                confirm_close: Some(confirm_close),
                on_focus: Some({
                    let view = view.clone();
                    // The page is not shown yet while it is pushed.
                    Rc::new(move || {
                        let view = view.clone();
                        glib::idle_add_local_once(move || view.focus_content());
                    })
                }),
                default_widget: None,
                close_keys: crate::window::inline_host::escape_key,
                // Esc also works while the files load (and the focus is not in
                // the view yet); the view asks to save edits first.
                escape_anywhere: true,
                // Alt+Left copies a change here.
                alt_left_back: false,
            },
        );
        crate::window::inline_host::focus_page(parent, PAGE_ID);
    } else {
        window.connect_close_request(move |window| {
            let window = window.downgrade();
            if view.close_request(move || {
                if let Some(window) = window.upgrade() {
                    window.close();
                }
            }) {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        window.present();
    }
}
