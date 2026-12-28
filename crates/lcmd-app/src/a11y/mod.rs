//! Accessible names for controls that GTK cannot name by itself.
//!
//! A screen reader says what a control is and what it edits. Buttons get their
//! name from their label or tooltip; entries, drop-downs, switches and spin
//! buttons need a label of their own, which GTK does not derive from the text
//! beside them. The accessibility audit (`a11y_audit.rs`, run by the
//! `a11y_audit_*` GUI tests) fails for controls without one.

#[cfg(test)]
pub(crate) mod a11y_audit;
#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;

use gtk::prelude::*;

/// Gives `widget` the accessible name `text`.
///
/// A drop-down is named after the item it shows, whatever label it is given,
/// because it keeps a `labelled-by` relation to that item: the relation goes
/// first, or a screen reader says only "Ask, combo box" for the setting
/// "When a file exists".
pub(crate) fn label(widget: &impl IsA<gtk::Accessible>, text: &str) {
    if let Some(dropdown) = widget.dynamic_cast_ref::<gtk::DropDown>() {
        dropdown.reset_relation(gtk::AccessibleRelation::LabelledBy);
        // GTK sets the relation again whenever the choice changes.
        if !dropdown.has_css_class(DROPDOWN_CLASS) {
            dropdown.add_css_class(DROPDOWN_CLASS);
            dropdown.connect_selected_item_notify(|dropdown| {
                dropdown.reset_relation(gtk::AccessibleRelation::LabelledBy);
            });
            // and when the shown item is first built, as the drop-down maps.
            dropdown.connect_map(|dropdown| {
                let weak = dropdown.downgrade();
                glib::idle_add_local_once(move || {
                    if let Some(dropdown) = weak.upgrade() {
                        dropdown.reset_relation(gtk::AccessibleRelation::LabelledBy);
                    }
                });
            });
        }
    }
    widget.update_property(&[gtk::accessible::Property::Label(text)]);
}

/// Says `text` to a screen reader without moving the focus.
///
/// The window of `widget` says it: GTK drops an announcement of a widget that
/// no assistive technology has asked about yet (the status line of the viewer,
/// a notice that only just appeared), and a window has always been asked
/// about.
///
/// On Windows nothing is said: GTK's accessibility backend there (4.24) does
/// not implement announcements, and the call jumps through a null function
/// pointer and ends the process (0xC0000005), which the command palette did
/// at its first search result. GTK's test backend (`GTK_A11Y=test`, used by
/// the accessibility audit) has the same gap.
pub(crate) fn announce(widget: &impl IsA<gtk::Accessible>, text: &str) {
    announce_with_priority(widget, text, gtk::AccessibleAnnouncementPriority::Medium);
}

/// [`announce`] with a priority of its own, `High` for what may interrupt.
pub(crate) fn announce_with_priority(
    widget: &impl IsA<gtk::Accessible>,
    text: &str,
    priority: gtk::AccessibleAnnouncementPriority,
) {
    #[cfg(test)]
    ANNOUNCED.with(|log| log.borrow_mut().push(text.to_owned()));
    if cfg!(windows) || std::env::var_os("GTK_A11Y").is_some_and(|backend| backend == "test") {
        return;
    }
    match window_of(widget.upcast_ref()) {
        Some(window) => window.announce(text, priority),
        None => widget.announce(text, priority),
    }
}

/// The window that says what [`announce`] is given for `widget`.
fn window_of(widget: &gtk::Accessible) -> Option<gtk::Window> {
    widget
        .downcast_ref::<gtk::Widget>()
        .and_then(gtk::prelude::WidgetExt::root)
        .and_downcast()
}

#[cfg(test)]
thread_local! {
    static ANNOUNCED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Everything [`announce`] was asked to say on this thread since the last
/// call, oldest first (tests only: GTK offers no way to read it back).
#[cfg(test)]
pub(crate) fn take_announcements() -> Vec<String> {
    ANNOUNCED.with(|log| std::mem::take(&mut *log.borrow_mut()))
}

/// Marks a drop-down whose label is kept (`label`).
const DROPDOWN_CLASS: &str = "a11y-labelled-dropdown";

/// Names `widget` after `label_widget` (a `labelled-by` relation, which also
/// follows later changes of the label's text).
pub(crate) fn labelled_by(
    widget: &impl IsA<gtk::Accessible>,
    label_widget: &impl IsA<gtk::Accessible>,
) {
    widget.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
        label_widget.upcast_ref()
    ])]);
}

/// Names a list or table for screen readers. In a `ColumnView` or `ListView`
/// the focusable part (the one a screen reader announces) is the inner list
/// widget, so the name goes to every list-like part of the view.
pub(crate) fn name_list(view: &impl IsA<gtk::Widget>, text: &str) {
    let view = view.upcast_ref::<gtk::Widget>();
    label(view, text);
    let mut child = view.first_child();
    while let Some(part) = child {
        child = part.next_sibling();
        if matches!(
            part.accessible_role(),
            gtk::AccessibleRole::List | gtk::AccessibleRole::Grid | gtk::AccessibleRole::Tree
        ) {
            label(&part, text);
        }
    }
}

/// Style class that marks a widget hidden from assistive technology; the
/// audit reads it, because GTK offers no way to read the state back.
pub(crate) const HIDDEN_CLASS: &str = "a11y-hidden";

/// Hides a widget that only decorates (a line-number gutter, a divider) from
/// assistive technology.
pub(crate) fn hide(widget: &(impl IsA<gtk::Accessible> + IsA<gtk::Widget>)) {
    widget.update_state(&[gtk::accessible::State::Hidden(true)]);
    widget.add_css_class(HIDDEN_CLASS);
}

fn needs_name(widget: &gtk::Widget) -> bool {
    widget.is::<gtk::Editable>() && !widget.is::<libadwaita::PreferencesRow>()
        || widget.is::<gtk::DropDown>()
        || widget.is::<gtk::Switch>()
        || widget.is::<gtk::Scale>()
        || widget.is::<gtk::SpinButton>()
}

fn placeholder(widget: &gtk::Widget) -> Option<String> {
    let text = if let Some(entry) = widget.downcast_ref::<gtk::Entry>() {
        entry.placeholder_text()
    } else if let Some(entry) = widget.downcast_ref::<gtk::SearchEntry>() {
        entry.placeholder_text()
    } else if let Some(entry) = widget.downcast_ref::<gtk::PasswordEntry>() {
        entry.placeholder_text()
    } else {
        None
    };
    text.map(|text| text.to_string())
        .filter(|text| !text.is_empty())
}

/// Names the controls below `root` the way a form is read: an entry after its
/// placeholder, any control after the label right before it in the same box.
/// Controls that have a tooltip, and rows with a title (libadwaita names
/// those), are left alone. Call it once a dialog's content is complete.
pub(crate) fn name_controls(root: &gtk::Widget) {
    let mut previous: Option<gtk::Widget> = None;
    let mut child = root.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        // The parts of a composite (the text of an entry) are not controls.
        if widget.is::<libadwaita::PreferencesRow>() {
            previous = Some(widget);
            continue;
        }
        if needs_name(&widget) && widget.tooltip_text().is_none_or(|tip| tip.is_empty()) {
            if let Some(text) = placeholder(&widget) {
                label(&widget, &text);
            } else if let Some(label_widget) = previous
                .as_ref()
                .and_then(|w| w.downcast_ref::<gtk::Label>())
            {
                if widget.is::<gtk::DropDown>() {
                    // A drop-down is labelled by the item it shows; its label
                    // property says what the choice is for.
                    label(&widget, &label_widget.text());
                } else {
                    labelled_by(&widget, label_widget);
                }
            }
        } else {
            name_controls(&widget);
        }
        previous = Some(widget);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a widget has to say is said by its window, which assistive
    /// technology knows.
    #[test]
    #[ignore = "GUI test: needs its own process and an X11 display"]
    fn announce_speaks_through_the_window() {
        gtk::init().unwrap();
        let label = gtk::Label::new(None);
        assert_eq!(window_of(label.upcast_ref()), None);
        let window = gtk::Window::new();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&label);
        window.set_child(Some(&content));
        assert_eq!(window_of(label.upcast_ref()), Some(window.clone()));
        assert_eq!(window_of(window.upcast_ref()), Some(window));
    }
}
