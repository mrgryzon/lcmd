//! The control of a `choices` field: check boxes in a list, with a search
//! entry above a long one. The list is a `ListView`, so a thousand choices
//! cost no more than what is in view.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use gtk::prelude::*;

use crate::i18n::gettext;

/// A list with more choices has a search entry.
const SEARCHED_FROM: usize = 9;
/// The height the list scrolls at.
const LIST_HEIGHT: i32 = 200;

/// The choices that are checked, by their place in the list, and who is told.
#[derive(Default)]
struct Checked {
    set: RefCell<BTreeSet<usize>>,
    changed: RefCell<Option<Rc<dyn Fn()>>>,
}

impl Checked {
    fn set(&self, index: usize, on: bool) {
        let changed = if on {
            self.set.borrow_mut().insert(index)
        } else {
            self.set.borrow_mut().remove(&index)
        };
        let tell = self.changed.borrow().clone();
        if changed && let Some(tell) = tell {
            tell();
        }
    }
}

pub(super) struct ChoiceList {
    pub(super) widget: gtk::Box,
    pub(super) search: Option<gtk::SearchEntry>,
    pub(super) list: gtk::ListView,
    values: Vec<String>,
    checked: Rc<Checked>,
    /// The items anew, to show check boxes set by code.
    store: gio::ListStore,
}

/// The place in the list of the choices that `item` of the model stands for.
fn index_of(item: &gtk::ListItem) -> Option<usize> {
    item.item()
        .and_downcast::<glib::BoxedAnyObject>()
        .map(|object| *object.borrow::<usize>())
}

fn factory(labels: Rc<Vec<String>>, checked: &Rc<Checked>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let state = Rc::clone(checked);
    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let label = gtk::Label::new(None);
        label.set_xalign(0.0);
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        let check = gtk::CheckButton::new();
        check.set_child(Some(&label));
        // Enter accepts the form; Space checks.
        crate::dialogs::dialog_defaults::activate_default_from_entries(&check);
        let weak = item.downgrade();
        let state = Rc::downgrade(&state);
        check.connect_toggled(move |check| {
            if let (Some(item), Some(state)) = (weak.upgrade(), state.upgrade())
                && let Some(index) = index_of(&item)
            {
                state.set(index, check.is_active());
            }
        });
        // The check box is the stop, not the row around it.
        item.set_focusable(false);
        item.set_activatable(false);
        item.set_child(Some(&check));
    });
    let state = Rc::clone(checked);
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let (Some(index), Some(check)) = (
            index_of(item),
            item.child().and_downcast::<gtk::CheckButton>(),
        ) else {
            return;
        };
        let text = labels.get(index).map_or("", String::as_str);
        if let Some(label) = check.child().and_downcast::<gtk::Label>() {
            label.set_label(text);
        }
        crate::a11y::label(&check, text);
        let on = state.set.borrow().contains(&index);
        check.set_active(on);
    });
    factory
}

impl ChoiceList {
    /// A list of `choices` as value and label, named `name`.
    pub(super) fn new(choices: Vec<(String, String)>, name: &str) -> Self {
        let (values, labels): (Vec<String>, Vec<String>) = choices.into_iter().unzip();
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let items: Vec<glib::BoxedAnyObject> =
            (0..values.len()).map(glib::BoxedAnyObject::new).collect();
        store.extend_from_slice(&items);
        let checked = Rc::new(Checked::default());
        let long = values.len() >= SEARCHED_FROM;
        let folded: Vec<String> = labels.iter().map(|label| label.to_lowercase()).collect();
        let needle = Rc::new(RefCell::new(String::new()));
        let wanted = Rc::clone(&needle);
        let filter = gtk::CustomFilter::new(move |object| {
            let needle = wanted.borrow();
            needle.is_empty()
                || object
                    .downcast_ref::<glib::BoxedAnyObject>()
                    .and_then(|object| folded.get(*object.borrow::<usize>()))
                    .is_some_and(|label| label.contains(needle.as_str()))
        });
        let filtered = gtk::FilterListModel::new(Some(store.clone()), Some(filter.clone()));
        let list = gtk::ListView::new(
            Some(gtk::NoSelection::new(Some(filtered))),
            Some(factory(Rc::new(labels), &checked)),
        );
        list.set_tab_behavior(gtk::ListTabBehavior::Item);
        crate::a11y::label(&list, name);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(LIST_HEIGHT)
            .child(&list)
            .build();
        scroller.set_focusable(false);
        scroller.add_css_class("frame");
        scroller.add_css_class("plugin-choices");
        // The list does not shrink under the search when nothing matches.
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let search = long.then(|| {
            let search = gtk::SearchEntry::new();
            search.set_placeholder_text(Some(&gettext("Search the list")));
            // Translators: {field} is the label of a list to choose from.
            let label =
                crate::i18n::Fill::fill(gettext("Search “{field}”").as_str(), &[("field", &name)]);
            crate::a11y::label(&search, &label);
            search.connect_search_changed(move |search| {
                *needle.borrow_mut() = search.text().to_lowercase();
                filter.changed(gtk::FilterChange::Different);
            });
            widget.append(&search);
            search
        });
        widget.append(&scroller);
        Self {
            widget,
            search,
            list,
            values,
            checked,
            store,
        }
    }

    /// The checked values, in the order of the list.
    pub(super) fn values(&self) -> Vec<String> {
        self.checked
            .set
            .borrow()
            .iter()
            .filter_map(|index| self.values.get(*index).cloned())
            .collect()
    }

    /// Checks `values` and no others; says nothing about it.
    pub(super) fn set(&self, values: &[&str]) {
        let chosen: BTreeSet<usize> = self
            .values
            .iter()
            .enumerate()
            .filter(|(_, value)| values.contains(&value.as_str()))
            .map(|(index, _)| index)
            .collect();
        if *self.checked.set.borrow() == chosen {
            return;
        }
        *self.checked.set.borrow_mut() = chosen;
        // Rows in view are bound again.
        let count = self.store.n_items();
        self.store.items_changed(0, count, count);
    }

    pub(super) fn connect_changed(&self, changed: Rc<dyn Fn()>) {
        *self.checked.changed.borrow_mut() = Some(changed);
    }
}
