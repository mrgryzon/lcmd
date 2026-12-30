//! Shared default-action wiring for dialogs with a primary button.
//!
//! GTK activates a window's default widget when Enter is pressed on a widget
//! that does not consume the key itself, and a `gtk::Entry` forwards Enter to
//! it when `activates-default` is set. Building a button with the
//! `suggested-action` style only highlights it; it is not the default widget.
//! Every form dialog calls one of the functions below once its content is
//! complete so that Enter and the highlighted button always agree.
//!
//! Widgets that legitimately handle Enter keep doing so: drop-downs open their
//! popup, a focused non-default button is activated, and multi-line text views
//! insert a newline. An insensitive default button ignores Enter, so validation
//! that disables the button also blocks the keyboard path.

/// Default content width in pixels of form dialogs (Copy, Move, Pack, links…).
pub(crate) const FORM_WIDTH: i32 = 480;
/// Content width of forms with a list, a preview or long paths.
pub(crate) const WIDE_FORM_WIDTH: i32 = 520;
/// Content width of dialogs with several pages or a file list.
pub(crate) const LARGE_WIDTH: i32 = 640;
/// Default content width of question dialogs: never narrower than a form, and
/// wide enough for a row of five answers.
pub(crate) const QUESTION_WIDTH: i32 = 560;

use adw::prelude::{AdwDialogExt, ComboRowExt};
use gtk::prelude::*;
use libadwaita as adw;

/// Gives `chooser` the type of the file it saves, the files ending in
/// `suffix`. Without one, Windows shows an empty "Save as type".
pub(crate) fn set_file_type(chooser: &gtk::FileDialog, name: &str, suffix: &str) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(name));
    filter.add_suffix(suffix);
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    chooser.set_filters(Some(&filters));
    chooser.set_default_filter(Some(&filter));
}

/// Keeps `value` as long as `dialog` exists.
///
/// GTK has no garbage collection: a handler of a field that holds the form the
/// field belongs to (or an `update` closure that holds the field) keeps the whole
/// dialog in memory forever after it closed. So the dialog holds the form, and
/// the handlers of its fields only a weak reference.
pub(crate) fn keep_in(dialog: &impl IsA<gtk::Widget>, value: impl Sized + 'static) {
    dialog.connect_destroy(move |_| {
        let _ = &value;
    });
}

/// `update` for the handlers of the fields it reads: the dialog keeps it (see
/// [`keep_in`]), and what is returned does nothing once the dialog is gone.
/// `update` must not hold the dialog itself.
pub(crate) fn while_open(
    dialog: &impl IsA<gtk::Widget>,
    update: impl Fn() + 'static,
) -> impl Fn() + Clone + 'static {
    let update = std::rc::Rc::new(update);
    let weak = std::rc::Rc::downgrade(&update);
    keep_in(dialog, update);
    move || {
        if let Some(update) = weak.upgrade() {
            update();
        }
    }
}

/// The row of buttons at the bottom of a form dialog: right-aligned, the
/// dismissing button (Cancel) first and the default one last. See
/// docs/UI.md, "Window types and layout".
pub(crate) fn button_row() -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.set_halign(gtk::Align::End);
    row.set_margin_top(6);
    row
}

/// The heading line of a dialog whose title is not in a header bar.
pub(crate) fn heading(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("title-3");
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label
}

/// The content box of a form dialog: the margins of `.dialog-content`
/// (compact-aware), the heading and, when given, a text below it. Use [`form`]
/// unless the form arranges its content itself (a scroller above the buttons).
pub(crate) fn form_content(title: &str, body: Option<&str>) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.add_css_class("dialog-content");
    content.append(&heading(title));
    if let Some(body) = body {
        let label = gtk::Label::new(Some(body));
        label.set_xalign(0.0);
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        content.append(&label);
    }
    content
}

/// A form dialog `width` px wide, titled and headed `title`; the fields and the
/// [`button_row`] go into the returned box.
pub(crate) fn form(title: &str, body: Option<&str>, width: i32) -> (adw::Dialog, gtk::Box) {
    let dialog = adw::Dialog::new();
    dialog.set_title(title);
    dialog.set_content_width(width);
    let content = form_content(title, body);
    dialog.set_child(Some(&content));
    (dialog, content)
}

/// A [`form`] that can be taller than the window: what goes into the second box
/// scrolls, what goes into the third (the [`button_row`]) stays in view below.
pub(crate) fn scrolled_form(title: &str, width: i32) -> (adw::Dialog, gtk::Box, gtk::Box) {
    let dialog = adw::Dialog::new();
    dialog.set_title(title);
    dialog.set_content_width(width);
    let content = form_content(title, None);
    content.add_css_class("dialog-content-scrolled");
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&content)
        .build();
    // Tab goes to the fields, not to what scrolls them.
    scroller.set_focusable(false);
    let footer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    footer.add_css_class("dialog-content-footer");
    let both = gtk::Box::new(gtk::Orientation::Vertical, 0);
    both.append(&scroller);
    both.append(&footer);
    dialog.set_child(Some(&both));
    grow_with_content(&dialog, &scroller.vadjustment());
    (dialog, content, footer)
}

/// `AdwDialog` keeps the height it was presented with, and a scroller does not
/// ask for more, so a section that opens later would show in a slit: make the
/// dialog taller when its content no longer fits. In a window that is too low
/// the dialog stops at the window and the content scrolls.
pub(crate) fn grow_with_content(dialog: &adw::Dialog, adjustment: &gtk::Adjustment) {
    let dialog = dialog.downgrade();
    adjustment.connect_changed(move |adjustment| {
        if adjustment.upper() <= adjustment.page_size() {
            return;
        }
        let dialog = dialog.clone();
        // Not while GTK is allocating.
        glib::idle_add_local_once(move || {
            let Some(dialog) = dialog.upgrade() else {
                return;
            };
            let Some(child) = dialog.child().filter(|child| child.width() > 0) else {
                return;
            };
            // A scroller measures wrapped text as if it did not wrap, so also
            // count what does not fit the height it got.
            let missing = scroller_overflow(&child);
            let natural = child
                .measure(gtk::Orientation::Vertical, child.width())
                .1
                .max(child.height() + missing);
            if natural > dialog.content_height() {
                dialog.set_content_height(natural);
            }
        });
    });
}

/// How many pixels of the first scroller below `widget` are out of view.
fn scroller_overflow(widget: &gtk::Widget) -> i32 {
    let mut child = widget.first_child();
    while let Some(current) = child {
        if let Some(scroller) = current.downcast_ref::<gtk::ScrolledWindow>() {
            let adjustment = scroller.vadjustment();
            #[allow(clippy::cast_possible_truncation)]
            return (adjustment.upper() - adjustment.page_size())
                .ceil()
                .max(0.0) as i32;
        }
        child = current.next_sibling();
    }
    0
}

/// The caption above a field, left-aligned, with the field as its mnemonic
/// widget (which also names it for a screen reader). Append it just before the
/// field.
pub(crate) fn caption(text: &str, field: &impl IsA<gtk::Widget>) -> gtk::Label {
    let label = group_caption(text);
    label.set_mnemonic_widget(Some(field));
    label
}

/// The caption above several checkboxes or radio buttons, which keep their own
/// labels as names.
pub(crate) fn group_caption(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.add_css_class("dim-label");
    label
}

/// Makes `field` the widget that has the focus when `dialog` is shown, instead
/// of the first focusable one or, in a question with an entry, the default
/// answer. Call it before presenting the dialog.
pub(crate) fn initial_focus(dialog: &impl IsA<adw::Dialog>, field: &impl IsA<gtk::Widget>) {
    dialog.set_focus(Some(field));
    // `set_default_response` of a question sets the focus too, and may be
    // called after this: have the last word once the field is on screen.
    let shown = std::cell::Cell::new(false);
    field.connect_map(move |field| {
        if !shown.replace(true) {
            let field = field.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(field) = field.upgrade() {
                    field.grab_focus();
                }
            });
        }
    });
}

/// Shows the chosen value of `combo` in full: its own label ellipsizes it to
/// "Sam…" when the row's title and subtitle leave it little room; this one
/// wraps. The model must be a `GtkStringList`; other rows are left alone.
pub(crate) fn show_whole_choice(combo: &adw::ComboRow) {
    let Some(model) = combo.model().and_downcast::<gtk::StringList>() else {
        return;
    };
    let longest = (0..model.n_items())
        .filter_map(|at| model.string(at))
        .map(|text| text.chars().count())
        .max()
        .unwrap_or(0);
    // Room for short choices in one line, without widening a narrow window.
    let width = i32::try_from(longest.min(14)).unwrap_or(14);
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            let label = gtk::Label::new(None);
            label.set_xalign(1.0);
            label.set_justify(gtk::Justification::Right);
            label.set_width_chars(width);
            label.set_max_width_chars(24);
            label.set_wrap(true);
            label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            item.set_child(Some(&label));
        }
    });
    factory.connect_bind(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>()
            && let Some(label) = item.child().and_downcast::<gtk::Label>()
            && let Some(choice) = item.item().and_downcast::<gtk::StringObject>()
        {
            label.set_label(&choice.string());
        }
    });
    // The popup keeps its rows, with the mark on the chosen one.
    combo.set_list_factory(combo.factory().as_ref());
    combo.set_factory(Some(&factory));
}

/// Shows the choices in the popup of `combo` in full: its own rows ellipsize
/// long ones; these wrap, with the mark on the chosen one. The model must be a
/// `GtkStringList`; other rows are left alone.
pub(crate) fn show_whole_list(combo: &adw::ComboRow) {
    let Some(model) = combo.model().and_downcast::<gtk::StringList>() else {
        return;
    };
    let longest = (0..model.n_items())
        .filter_map(|at| model.string(at))
        .map(|text| text.chars().count())
        .max()
        .unwrap_or(0);
    let width = i32::try_from(longest.min(30)).unwrap_or(30);
    let factory = gtk::SignalListItemFactory::new();
    let weak = combo.downgrade();
    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let label = gtk::Label::new(None);
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.set_width_chars(width);
        label.set_max_width_chars(40);
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        let mark = gtk::Image::from_icon_name("object-select-symbolic");
        crate::a11y::hide(&mark);
        content.append(&label);
        content.append(&mark);
        item.set_child(Some(&content));
        let show = {
            let item = item.downgrade();
            let mark = mark.clone();
            move |combo: &adw::ComboRow| {
                if let Some(item) = item.upgrade() {
                    let chosen = item.item().is_some() && item.item() == combo.selected_item();
                    mark.set_opacity(if chosen { 1.0 } else { 0.0 });
                }
            }
        };
        if let Some(combo) = weak.upgrade() {
            combo.connect_selected_notify(show.clone());
        }
        let weak = weak.clone();
        item.connect_item_notify(move |_| {
            if let Some(combo) = weak.upgrade() {
                show(&combo);
            }
        });
    });
    factory.connect_bind(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>()
            && let Some(content) = item.child()
            && let Some(label) = content.first_child().and_downcast::<gtk::Label>()
            && let Some(choice) = item.item().and_downcast::<gtk::StringObject>()
        {
            label.set_label(&choice.string());
        }
    });
    combo.set_list_factory(Some(&factory));
}

/// Descendants that should forward Enter to the default widget.
fn for_each_widget(root: &gtk::Widget, visit: &mut dyn FnMut(&gtk::Widget)) {
    visit(root);
    let mut child = root.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        for_each_widget(&widget, visit);
    }
}

/// `GtkCheckButton` binds Enter to toggling itself, so the default widget is
/// never reached from a checkbox. Dialog checkboxes are plain options, so Enter
/// on one runs the default action like Enter in an entry does; Space still
/// toggles.
fn forward_enter(check: &gtk::CheckButton) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed(|controller, key, _, modifiers| {
        let enter = matches!(
            key,
            gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter | gtk::gdk::Key::ISO_Enter
        );
        let widget = controller.widget();
        match widget {
            Some(widget) if enter && modifiers.is_empty() => {
                widget.activate_default();
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    });
    check.add_controller(keys);
}

/// Makes single-line entries, spin buttons and checkboxes below `root` activate
/// the default widget on Enter, and gives unlabelled controls an accessible
/// name (`a11y::name_controls`). Returns how many widgets were changed.
pub(crate) fn activate_default_from_entries(root: &impl IsA<gtk::Widget>) -> usize {
    // The same moment names the form's controls for screen readers.
    crate::a11y::name_controls(root.upcast_ref());
    let mut changed = 0;
    for_each_widget(root.upcast_ref(), &mut |widget| {
        if let Some(entry) = widget.downcast_ref::<gtk::Entry>() {
            entry.set_activates_default(true);
        } else if let Some(entry) = widget.downcast_ref::<gtk::PasswordEntry>() {
            entry.set_activates_default(true);
        } else if let Some(check) = widget.downcast_ref::<gtk::CheckButton>() {
            forward_enter(check);
        } else if let Some(spin) = widget.downcast_ref::<gtk::SpinButton>() {
            spin.set_activates_default(true);
        } else {
            return;
        }
        changed += 1;
    });
    changed
}

/// Makes `button` the default action of an in-window `adw::Dialog`. Escape
/// already closes the dialog through `adw::Dialog`'s own close handling.
pub(crate) fn set_dialog_default(dialog: &adw::Dialog, button: &impl IsA<gtk::Widget>) {
    if let Some(content) = dialog.child() {
        activate_default_from_entries(&content);
    }
    dialog.set_default_widget(Some(button));
}

/// A list of its own for a row that only informs, shown when the row is, so
/// that Tab passes it: a list leaves out a row that cannot be focused only when
/// the row is all it has. Elsewhere Tab would skip the rows after it too.
pub(crate) fn note_group(row: &impl IsA<adw::PreferencesRow>) -> adw::PreferencesGroup {
    use adw::prelude::PreferencesGroupExt as _;

    let row = row.upcast_ref::<adw::PreferencesRow>();
    row.set_focusable(false);
    let group = adw::PreferencesGroup::new();
    group.add(row);
    row.bind_property("visible", &group, "visible")
        .sync_create()
        .build();
    group
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Who may build an `adw::AlertDialog` (nobody) or use the title styles
    /// (the helpers only). Forms use [`form`], questions `QuestionDialog`;
    /// nothing is added to the lists.
    #[test]
    fn dialogs_are_built_only_by_the_helpers() {
        let allowed: [(&str, &[&str]); 3] = [
            ("adw::AlertDialog", &[]),
            ("\"title-2\"", &["dialogs/question_dialog.rs"]),
            ("\"title-3\"", &["dialogs/dialog_defaults.rs"]),
        ];
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_files(&source, &mut files);
        assert!(files.len() > 100, "the sources were not found");
        for (what, allowed) in allowed {
            let mut users: Vec<String> = files
                .iter()
                .filter(|path| {
                    std::fs::read_to_string(path)
                        .expect("source file")
                        .lines()
                        .any(|line| !line.trim_start().starts_with("//") && line.contains(what))
                })
                .map(|path| {
                    path.strip_prefix(&source)
                        .expect("below src")
                        .components()
                        .map(|part| part.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/")
                })
                // This test names all three.
                .filter(|path| {
                    path != "dialogs/dialog_defaults.rs" || allowed.contains(&path.as_str())
                })
                .collect();
            users.sort();
            assert_eq!(users, allowed, "users of {what}");
        }
    }

    fn rust_files(directory: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(directory).expect("source folder") {
            let path = entry.expect("source entry").path();
            if path.is_dir() {
                rust_files(&path, files);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }

    #[test]
    #[ignore = "requires a graphical display and a dedicated GTK thread"]
    fn entries_forward_enter_to_the_default_widget() {
        gtk::init().unwrap();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let entry = gtk::Entry::new();
        let nested = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let password = gtk::PasswordEntry::new();
        nested.append(&password);
        content.append(&entry);
        content.append(&nested);
        content.append(&gtk::CheckButton::new());
        assert_eq!(activate_default_from_entries(&content), 3);
        assert!(entry.activates_default());
        assert!(password.activates_default());
    }
}
