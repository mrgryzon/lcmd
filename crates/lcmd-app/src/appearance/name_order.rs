//! The `panels.sort_ignore_case` and `panels.sort_by_language` settings: the
//! order of names everywhere ([`lcmd_core::name_order`]). Like
//! [`crate::appearance::size_format`], process-wide state, set at start-up and
//! whenever a setting changes.

use std::cell::RefCell;
use std::sync::RwLock;

use gtk::prelude::*;
use lcmd_core::{NameOrder, PanelsConfig};

/// The locale of the user for sorting; `None` in the `C` locale, and in tests
/// that give none.
static LOCALE: RwLock<Option<String>> = RwLock::new(None);

thread_local! {
    /// The lists that sort names by themselves (search, synchronization).
    static SORTED: RefCell<Vec<glib::WeakRef<gtk::ColumnView>>> =
        const { RefCell::new(Vec::new()) };
}

/// Sorts `view` again whenever the order of names changes, for as long as it
/// lives. The panels need not: their listings are sorted by the state.
pub(crate) fn resort_on_change(view: &gtk::ColumnView) {
    SORTED.with_borrow_mut(|views| {
        views.retain(|view| view.upgrade().is_some());
        views.push(view.downgrade());
    });
}

fn resort() {
    // Not under the borrow: sorting again runs the lists' own code.
    let views: Vec<gtk::ColumnView> =
        SORTED.with_borrow(|views| views.iter().filter_map(glib::WeakRef::upgrade).collect());
    for view in views {
        let columns = view.columns();
        for sorter in (0..columns.n_items())
            .filter_map(|index| columns.item(index).and_downcast::<gtk::ColumnViewColumn>())
            .filter_map(|column| column.sorter())
        {
            sorter.changed(gtk::SorterChange::Different);
        }
    }
}

/// The locale whose rules [`apply`] uses when the user wants them.
pub(crate) fn set_locale(locale: Option<String>) {
    *LOCALE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = locale;
}

/// Makes the order of `panels` the current one and returns it.
pub(crate) fn apply(panels: &PanelsConfig) -> NameOrder {
    let locale = LOCALE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let order = NameOrder::new(
        panels.sort_ignore_case,
        locale.as_deref().filter(|_| panels.sort_by_language),
    );
    let changed = NameOrder::current() != order;
    NameOrder::set_current(order.clone());
    if changed {
        drop(locale);
        resort();
    }
    order
}
