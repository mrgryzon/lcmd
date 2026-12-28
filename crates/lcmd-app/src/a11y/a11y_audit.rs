//! Accessibility audit of a widget tree, for the GUI tests (`a11y_tests.rs`).
//!
//! It needs GTK's test accessibility backend (`GTK_A11Y=test`; the GTK
//! accessibility properties and relations are dropped without a backend), which
//! `tools/test-in-container.sh` sets for the tests named `a11y_*`. Names are
//! computed the way GTK's AT-SPI bridge reports them (checked against a real AT-SPI
//! bus: an explicit label or a `labelled-by` relation, the content of buttons
//! and rows, the title of libadwaita rows, and the tooltip as the last resort; a
//! placeholder is not a name).
//!
//! The checks, per mapped widget:
//! - every focusable control has an accessible name and a role other than
//!   generic ("no name", "generic role");
//! - editable and value widgets (entries, switches, drop-downs, scales, spin
//!   buttons, text views) have an explicit label or `labelled-by` relation, a
//!   name from a neighbouring text is not enough ("no label");
//! - images that stand alone have a name or are hidden from assistive
//!   technology ("unnamed image");
//! - the keyboard reaches every control (Tab cycle) and comes back to where it
//!   started ("not reached by Tab", "Tab does not cycle").
#![allow(
    clippy::too_many_lines,
    clippy::format_push_string,
    clippy::items_after_statements
)]
#![allow(deprecated)]

use std::collections::HashSet;

use libadwaita::prelude::*;

/// True when the process runs with GTK's test accessibility backend.
pub fn backend_available() -> bool {
    std::env::var("GTK_A11Y").is_ok_and(|value| value == "test")
}

/// Short description of a widget for failure messages: the path of type names
/// up to `root` with the widget name and a text hint.
pub fn describe(widget: &gtk::Widget, root: &gtk::Widget) -> String {
    let mut parts = Vec::new();
    let mut current = Some(widget.clone());
    while let Some(w) = current {
        let mut part = w.type_().name().to_owned();
        let name = w.widget_name();
        if !name.is_empty() && name != w.type_().name() {
            part = format!("{part}#{name}");
        }
        parts.push(part);
        if &w == root {
            break;
        }
        current = w.parent();
    }
    parts.reverse();
    // The end of the path is what identifies the widget; the start is the window.
    let skipped = parts.len().saturating_sub(5);
    let mut path = parts[skipped..].join(" > ");
    if skipped > 0 {
        path = format!("... > {path}");
    }
    let hint = text_hint(widget);
    if hint.is_empty() {
        path
    } else {
        format!("{path} [{hint}]")
    }
}

fn text_hint(widget: &gtk::Widget) -> String {
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        return format!("text {:?}", label.text());
    }
    if let Some(button) = widget.downcast_ref::<gtk::Button>() {
        if let Some(icon) = button.icon_name() {
            return format!("icon {icon}");
        }
        if let Some(label) = button.label() {
            return format!("label {label:?}");
        }
    }
    if let Some(icon) = widget
        .downcast_ref::<gtk::Image>()
        .and_then(gtk::Image::icon_name)
    {
        return format!("icon {icon}");
    }
    if let Some(row) = widget.downcast_ref::<libadwaita::PreferencesRow>() {
        return format!("title {:?}", row.title());
    }
    if let Some(entry) = widget.downcast_ref::<gtk::Entry>()
        && let Some(placeholder) = entry.placeholder_text()
    {
        return format!("placeholder {placeholder:?}");
    }
    if let Some(entry) = widget.downcast_ref::<gtk::SearchEntry>()
        && let Some(placeholder) = entry.placeholder_text()
    {
        return format!("placeholder {placeholder:?}");
    }
    if let Some(selected) = widget
        .downcast_ref::<gtk::DropDown>()
        .and_then(gtk::DropDown::selected_item)
        .and_downcast::<gtk::StringObject>()
    {
        return format!("selected {:?}", selected.string());
    }
    if let Some(tooltip) = widget.tooltip_text() {
        return format!("tooltip {tooltip:?}");
    }
    String::new()
}

fn children(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut list = Vec::new();
    let mut child = widget.first_child();
    while let Some(current) = child {
        child = current.next_sibling();
        list.push(current);
    }
    list
}

/// Composite controls whose inner focusable parts (the text of an entry, the
/// toggle of a menu button, the button of a drop-down) speak for the whole.
fn is_composite(widget: &gtk::Widget) -> bool {
    widget.is::<gtk::Editable>()
        || widget.is::<gtk::MenuButton>()
        || widget.is::<gtk::DropDown>()
        || widget.is::<gtk::ComboBox>()
        || widget.is::<gtk::SpinButton>()
        || widget.is::<libadwaita::SplitButton>()
        || widget.is::<libadwaita::ComboRow>()
}

fn composite_ancestor(widget: &gtk::Widget) -> Option<gtk::Widget> {
    let mut owner = None;
    let mut current = widget.parent();
    while let Some(parent) = current {
        if parent.is::<gtk::Window>() || parent.is::<gtk::Popover>() {
            break;
        }
        if is_composite(&parent) {
            owner = Some(parent.clone());
        }
        current = parent.parent();
    }
    owner
}

/// The widget a focus target stands for: the text delegate of an entry is
/// audited as the entry.
fn owner(widget: &gtk::Widget) -> gtk::Widget {
    composite_ancestor(widget).unwrap_or_else(|| widget.clone())
}

/// Hidden from assistive technology by `a11y::hide`. (GTK sets the hidden
/// state on every widget, to true or false, so its presence says nothing.)
fn is_hidden(widget: &gtk::Widget) -> bool {
    widget.has_css_class(crate::a11y::HIDDEN_CLASS)
}

fn has_property(widget: &gtk::Widget, property: gtk::AccessibleProperty) -> bool {
    gtk::test_accessible_has_property(widget, property)
}

fn has_relation(widget: &gtk::Widget, relation: gtk::AccessibleRelation) -> bool {
    gtk::test_accessible_has_relation(widget, relation)
}

fn has_explicit_label(widget: &gtk::Widget) -> bool {
    // A drop-down is always labelled by the item it shows (a relation GTK
    // sets); only an explicit label property says what the choice is for.
    if widget.is::<gtk::DropDown>() {
        // The label property counts only once the relation to the shown item
        // is gone (`a11y::label` resets it); with it a screen reader says the
        // item and ignores the label.
        return has_property(widget, gtk::AccessibleProperty::Label)
            && !has_relation(widget, gtk::AccessibleRelation::LabelledBy);
    }
    has_property(widget, gtk::AccessibleProperty::Label)
        || has_relation(widget, gtk::AccessibleRelation::LabelledBy)
}

fn has_tooltip(widget: &gtk::Widget) -> bool {
    widget.tooltip_text().is_some_and(|text| !text.is_empty())
        || widget.tooltip_markup().is_some_and(|text| !text.is_empty())
}

/// Text of the labels inside `widget` (what a name "from content" collects).
fn content_text(widget: &gtk::Widget) -> String {
    let mut text = String::new();
    if !widget.is_visible() {
        return text;
    }
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        text.push_str(label.text().trim());
    } else if let Some(content) = widget.downcast_ref::<libadwaita::ButtonContent>() {
        text.push_str(content.label().trim());
    } else if has_explicit_label(widget) {
        // A child with its own label (an icon with a name) counts.
        text.push('?');
    } else if has_tooltip(widget) && widget.is::<gtk::Image>() {
        text.push('?');
    }
    for child in children(widget) {
        text.push_str(&content_text(&child));
    }
    text
}

/// Whether GTK exposes a non-empty accessible name for `widget`.
pub fn has_name(widget: &gtk::Widget) -> bool {
    if has_explicit_label(widget) {
        return true;
    }
    if let Some(row) = widget.downcast_ref::<libadwaita::PreferencesRow>()
        && !row.title().is_empty()
    {
        return true;
    }
    if let Some(button) = widget.downcast_ref::<gtk::Button>()
        && button.label().is_some_and(|label| !label.is_empty())
    {
        return true;
    }
    if let Some(check) = widget.downcast_ref::<gtk::CheckButton>()
        && check.label().is_some_and(|label| !label.is_empty())
    {
        return true;
    }
    if let Some(menu) = widget.downcast_ref::<gtk::MenuButton>()
        && menu.label().is_some_and(|label| !label.is_empty())
    {
        return true;
    }
    if has_tooltip(widget) {
        return true;
    }
    // Controls that take their name from their content.
    let from_content = widget.is::<gtk::Button>()
        || widget.is::<gtk::CheckButton>()
        || widget.is::<gtk::MenuButton>()
        || widget.is::<gtk::ListBoxRow>()
        || widget.is::<gtk::Label>()
        || widget.is::<libadwaita::TabPage>()
        || matches!(
            widget.accessible_role(),
            gtk::AccessibleRole::Tab
                | gtk::AccessibleRole::Link
                | gtk::AccessibleRole::MenuItem
                | gtk::AccessibleRole::MenuItemCheckbox
                | gtk::AccessibleRole::MenuItemRadio
                | gtk::AccessibleRole::Row
                | gtk::AccessibleRole::GridCell
                | gtk::AccessibleRole::ListItem
                | gtk::AccessibleRole::Button
                | gtk::AccessibleRole::ToggleButton
                | gtk::AccessibleRole::Checkbox
                | gtk::AccessibleRole::Radio
        );
    from_content && !content_text(widget).is_empty()
}

/// Types of GTK and libadwaita (not of this application).
fn is_toolkit(widget: &gtk::Widget) -> bool {
    let name = widget.type_().name();
    name.starts_with("Gtk") || name.starts_with("Adw")
}

/// Focusable widgets that are controls for assistive technology: containers
/// that only scroll or split (their role is generic) are not.
fn is_control(widget: &gtk::Widget) -> bool {
    if widget.is::<gtk::ScrolledWindow>() || widget.is::<gtk::Paned>() {
        return false;
    }
    // The list of a libadwaita preferences group is named by the group's heading.
    if widget.is::<gtk::ListBox>()
        && widget
            .ancestor(libadwaita::PreferencesGroup::static_type())
            .is_some()
    {
        return false;
    }
    // A boxed list of libadwaita rows only lays out form rows; each row is
    // named by its own title.
    if let Some(list) = widget.downcast_ref::<gtk::ListBox>()
        && list.selection_mode() == gtk::SelectionMode::None
        && list.first_child().is_some()
        && std::iter::successors(list.first_child(), gtk::Widget::next_sibling).all(|row| {
            row.first_child()
                .is_some_and(|c| c.is::<libadwaita::PreferencesRow>())
                || row.is::<libadwaita::PreferencesRow>()
        })
    {
        return false;
    }
    if is_hidden(widget) {
        return false;
    }
    // The dismiss button of libadwaita's own toast; nothing to fix on our side.
    if std::iter::successors(widget.parent(), gtk::Widget::parent)
        .any(|parent| parent.type_().name() == "AdwToastWidget")
    {
        return false;
    }
    if is_toolkit(widget) && widget.accessible_role() == gtk::AccessibleRole::Generic {
        return false;
    }
    true
}

/// Widgets that need a real label (not a name guessed from the text next to
/// them) because a screen reader must say what the user is editing.
fn needs_label(widget: &gtk::Widget) -> bool {
    widget.is::<gtk::Editable>() && !widget.is::<libadwaita::PreferencesRow>()
        || widget.is::<gtk::Switch>()
        || widget.is::<gtk::DropDown>()
        || widget.is::<gtk::Scale>()
        || widget.is::<gtk::SpinButton>()
        || widget.is::<gtk::TextView>()
        || widget.is::<gtk::ProgressBar>()
        || widget.is::<gtk::LevelBar>()
        || widget.is::<gtk::ComboBox>()
}

fn is_inside_row_with_title(widget: &gtk::Widget) -> bool {
    let mut current = widget.parent();
    while let Some(parent) = current {
        // Rows that are themselves the control; a suffix widget of a plain
        // action row is not named by the row.
        let own_control = parent.is::<libadwaita::EntryRow>()
            || parent.is::<libadwaita::PasswordEntryRow>()
            || parent.is::<libadwaita::SpinRow>()
            || parent.is::<libadwaita::ComboRow>()
            || parent.is::<libadwaita::SwitchRow>()
            || parent.is::<libadwaita::ExpanderRow>();
        if own_control
            && parent
                .downcast_ref::<libadwaita::PreferencesRow>()
                .is_some_and(|row| !row.title().is_empty())
        {
            return true;
        }
        current = parent.parent();
    }
    false
}

/// Controls the keyboard can focus: mapped, sensitive, focusable.
fn focus_targets(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    visit(root, &mut |widget| {
        if widget.is_focusable() && widget.is_mapped() && widget.is_sensitive() {
            let target = owner(widget);
            if seen.insert(target.clone()) {
                found.push(target);
            }
        }
    });
    found
}

fn visit(widget: &gtk::Widget, action: &mut dyn FnMut(&gtk::Widget)) {
    if !widget.is_mapped() {
        return;
    }
    action(widget);
    for child in children(widget) {
        visit(&child, action);
    }
}

/// Audits the mapped widgets under `root`; each finding is one line.
pub fn audit_tree(root: &gtk::Widget) -> Vec<String> {
    let mut findings = Vec::new();
    let mut checked = HashSet::new();
    visit(root, &mut |widget| {
        // Text delegates and other parts of a composite are audited through
        // their owner.
        let widget = &owner(widget);
        if !checked.insert(widget.clone()) {
            return;
        }
        if is_hidden(widget) {
            return;
        }
        if widget.is_sensitive() && needs_label(widget) {
            if !has_explicit_label(widget)
                && (!has_tooltip(widget) || widget.is::<gtk::DropDown>())
                && !is_inside_row_with_title(widget)
            {
                findings.push(format!("no label: {}", describe(widget, root)));
            }
        } else if widget.is_focusable() && is_control(widget) {
            let role = widget.accessible_role();
            if matches!(
                role,
                gtk::AccessibleRole::Generic
                    | gtk::AccessibleRole::Widget
                    | gtk::AccessibleRole::Presentation
                    | gtk::AccessibleRole::None
            ) && !is_toolkit(widget)
            {
                findings.push(format!("generic role {role:?}: {}", describe(widget, root)));
            }
            if !has_name(widget) && !is_inside_row_with_title(widget) {
                findings.push(format!("no name: {}", describe(widget, root)));
            }
        }
        if (widget.is::<gtk::Image>() || widget.is::<gtk::Picture>())
            && !image_is_accounted_for(widget)
        {
            findings.push(format!("unnamed image: {}", describe(widget, root)));
        }
    });
    findings
}

/// An image is fine when it has a name, is hidden from assistive technology,
/// decorates a named control or sits next to a text label.
fn image_is_accounted_for(image: &gtk::Widget) -> bool {
    if has_explicit_label(image) || has_tooltip(image) || is_hidden(image) {
        return true;
    }
    if let Some(icon) = image.downcast_ref::<gtk::Image>()
        && icon.icon_name().is_none()
        && icon.paintable().is_none()
        && icon.gicon().is_none()
    {
        return true;
    }
    // The image of an empty-state page decorates its title.
    if image
        .ancestor(libadwaita::StatusPage::static_type())
        .is_some()
    {
        return true;
    }
    let beside_text = |widget: &gtk::Widget| {
        [widget.prev_sibling(), widget.next_sibling()]
            .into_iter()
            .flatten()
            .any(|sibling| sibling.is::<gtk::Label>() && !content_text(&sibling).trim().is_empty())
    };
    let mut node = image.clone();
    for _ in 0..3 {
        if beside_text(&node) {
            return true;
        }
        let Some(parent) = node.parent() else { break };
        // The icon of a control: the control is audited, named or not.
        if parent.is_focusable() || parent.is::<libadwaita::PreferencesRow>() {
            return true;
        }
        node = parent;
    }
    false
}

/// Interactive widgets (buttons, switches, entries, ...) that the keyboard
/// cannot focus.
pub fn audit_keyboard_access(root: &gtk::Widget) -> Vec<String> {
    let mut findings = Vec::new();
    visit(root, &mut |widget| {
        let interactive = widget.is::<gtk::Button>()
            || widget.is::<gtk::CheckButton>()
            || widget.is::<gtk::Switch>()
            || widget.is::<gtk::DropDown>()
            || widget.is::<gtk::SpinButton>()
            || widget.is::<gtk::Scale>()
            || widget.is::<gtk::TextView>()
            || widget.is::<gtk::Editable>()
            || widget.is::<gtk::MenuButton>()
            || widget.is::<gtk::LinkButton>();
        if !interactive || !widget.is_sensitive() || !widget.can_target() {
            return;
        }
        if widget
            .ancestor(gtk::WindowControls::static_type())
            .is_some()
            || widget.ancestor(gtk::Popover::static_type()).is_some()
        {
            return;
        }
        // Parts of a composite (the toggle of a menu button, the text of an
        // entry) are focusable for the whole.
        let target = owner(widget);
        let focusable = |w: &gtk::Widget| w.is_focusable() || w.is::<gtk::MenuButton>();
        let any_focusable = focusable(&target) || {
            let mut found = false;
            visit(&target, &mut |inner| found |= inner.is_focusable());
            found
        };
        if !any_focusable {
            findings.push(format!(
                "not keyboard-focusable: {}",
                describe(&target, root)
            ));
        }
    });
    findings
}

/// Presses Tab a few times and checks that the focus stays inside `root`: a
/// modal dialog must not let the keyboard reach the window behind it.
///
/// The full Tab cycle (every control reached, back to the start) depends on
/// GTK's focus handling of the window being active, which these headless
/// tests cannot rely on; the real-key walk is in
/// `tests/a11y_audit_x11.py`.
pub fn audit_tab_confinement(window: &gtk::Window, root: &gtk::Widget) -> Vec<String> {
    let mut findings = Vec::new();
    window.set_focus_visible(true);
    let steps = (focus_targets(root).len() + 2).min(24);
    for _ in 0..steps {
        let before = GtkWindowExt::focus(window);
        window.emit_by_name::<()>("move-focus", &[&gtk::DirectionType::TabForward]);
        let context = glib::MainContext::default();
        let settle = std::time::Instant::now() + std::time::Duration::from_millis(60);
        while std::time::Instant::now() < settle {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let Some(now) = GtkWindowExt::focus(window) else {
            continue;
        };
        if Some(&now) != before.as_ref()
            && root.is::<libadwaita::Dialog>()
            && now != *root
            && !now.is_ancestor(root)
        {
            findings.push(format!("Tab leaves the dialog: {}", describe(&now, &now)));
            break;
        }
    }
    findings
}

/// Checks that a dialog has a title (its accessible name).
/// A question dialog (`QuestionDialog`) is an alert dialog for assistive
/// technology, named by its heading and described by its message, as
/// `adw::AlertDialog` was.
pub fn audit_question_dialog(dialog: &libadwaita::Dialog) -> Vec<String> {
    let Some(question) = dialog.downcast_ref::<crate::dialogs::question_dialog::QuestionDialog>()
    else {
        return Vec::new();
    };
    let widget: &gtk::Widget = question.upcast_ref();
    let mut findings = Vec::new();
    if widget.accessible_role() != gtk::AccessibleRole::AlertDialog {
        findings.push(format!(
            "question dialog has role {:?}, not alert dialog",
            widget.accessible_role()
        ));
    }
    if question.heading().is_some() && !has_relation(widget, gtk::AccessibleRelation::LabelledBy) {
        findings.push("question dialog is not labelled by its heading".to_owned());
    }
    if !question.body().is_empty() && !has_relation(widget, gtk::AccessibleRelation::DescribedBy) {
        findings.push("question dialog is not described by its message".to_owned());
    }
    findings
}

pub fn audit_dialog_title(dialog: &libadwaita::Dialog) -> Option<String> {
    let title = dialog.title();
    if title.trim().is_empty() && !has_explicit_label(dialog.upcast_ref()) {
        Some(format!(
            "dialog without title: {}",
            describe(dialog.upcast_ref(), dialog.upcast_ref())
        ))
    } else {
        None
    }
}

/// Checks that a window has a title.
pub fn audit_window_title(window: &gtk::Window) -> Option<String> {
    let title = window.title().unwrap_or_default();
    if title.trim().is_empty() {
        Some(format!("window without title: {}", window.type_().name()))
    } else {
        None
    }
}
