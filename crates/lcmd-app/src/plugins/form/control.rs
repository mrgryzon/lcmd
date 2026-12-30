//! The widget of one field of a plugin's form: what it holds, and what the
//! user changes in it. The rules of values are those of the protocol; a
//! control only gives what was entered.

use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::plugins::clean_text;
use lcmd_core::plugins::protocol::form::{Field, FieldKind, TextHint, is_date};
use libadwaita as adw;
use libadwaita::prelude::*;
use serde_json::Value;

use super::choices::ChoiceList;
use crate::dialogs::chooser::TooltipAway;
use crate::dialogs::history_entry::HistoryEntry;
use crate::i18n::gettext;

/// A drop-down with more entries can be searched.
const SEARCHED_FROM: usize = 9;

pub(super) enum Control {
    /// One line of text, also a path with its button.
    Line {
        widget: gtk::Widget,
        entry: gtk::Entry,
    },
    Number(gtk::Entry),
    Lines {
        widget: gtk::Widget,
        view: gtk::TextView,
    },
    Choice(gtk::DropDown, Vec<String>),
    Choices(ChoiceList),
    Switch(gtk::Switch),
    Secret(gtk::PasswordEntry),
    /// The rows of libadwaita, which carry their own label.
    TextRow(adw::EntryRow),
    NumberRow(adw::EntryRow),
    ComboRow(adw::ComboRow, Vec<String>),
    SwitchRow(adw::SwitchRow),
    PasswordRow(adw::PasswordEntryRow),
}

/// What the chooser of a file or folder could not give.
pub(super) type Refused = Rc<dyn Fn(String)>;

impl Control {
    /// The control of `field`, named `name`; `refused` is told why a chosen
    /// file or folder cannot be used.
    pub(super) fn new(field: &Field, name: &str, language: &str, refused: Refused) -> Self {
        let choices = |choices: &[lcmd_core::plugins::protocol::form::Choice]| {
            choices
                .iter()
                .map(|choice| (choice.value.clone(), clean_text(choice.label_in(language))))
                .collect::<Vec<_>>()
        };
        match &field.kind {
            FieldKind::Text { hint, .. } => match hint {
                TextHint::Plain => {
                    let entry = entry();
                    Self::Line {
                        widget: entry.clone().upcast(),
                        entry,
                    }
                }
                TextHint::File => path(false, refused),
                TextHint::Folder => path(true, refused),
                TextHint::Date => date(),
                TextHint::Lines(lines) => text_box(*lines),
                TextHint::Suggest(suggestions) => {
                    let suggestions: Vec<String> =
                        suggestions.iter().map(|text| clean_text(text)).collect();
                    let history = HistoryEntry::suggestions(&suggestions);
                    history.entry().set_width_chars(8);
                    Self::Line {
                        widget: history.widget().clone().upcast(),
                        entry: history.entry().clone(),
                    }
                }
            },
            FieldKind::Number { .. } => {
                let entry = entry();
                entry.set_input_purpose(gtk::InputPurpose::Digits);
                Self::Number(entry)
            }
            FieldKind::Choice { choices: list, .. } => {
                let (values, labels): (Vec<String>, Vec<String>) =
                    choices(list).into_iter().unzip();
                Self::Choice(drop_down(&labels), values)
            }
            FieldKind::Choices { choices: list, .. } => {
                Self::Choices(ChoiceList::new(choices(list), name))
            }
            FieldKind::Bool { .. } => {
                let switch = gtk::Switch::new();
                switch.set_valign(gtk::Align::Center);
                switch.set_halign(gtk::Align::End);
                Self::Switch(switch)
            }
            FieldKind::Secret => {
                let entry = gtk::PasswordEntry::new();
                entry.set_show_peek_icon(true);
                entry.set_width_chars(8);
                Self::Secret(entry)
            }
        }
    }

    /// The row of libadwaita for `field`, named `name`; `None` for a kind that
    /// has none, or a field with help, which such a row has no place for. A
    /// password has its help below the row.
    pub(super) fn row(field: &Field, name: &str, language: &str) -> Option<Self> {
        let entry_row = || {
            let row = adw::EntryRow::new();
            row.set_use_markup(false);
            row.set_title(name);
            row
        };
        if field.help_in(language).is_some() && field.kind != FieldKind::Secret {
            return None;
        }
        Some(match &field.kind {
            FieldKind::Text {
                hint: TextHint::Plain,
                ..
            } => Self::TextRow(entry_row()),
            FieldKind::Number { .. } => {
                let row = entry_row();
                row.set_input_purpose(gtk::InputPurpose::Digits);
                Self::NumberRow(row)
            }
            FieldKind::Choice { choices, .. } => {
                let (values, labels): (Vec<String>, Vec<String>) = choices
                    .iter()
                    .map(|choice| (choice.value.clone(), clean_text(choice.label_in(language))))
                    .unzip();
                let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
                let row = adw::ComboRow::builder()
                    .model(&gtk::StringList::new(&labels))
                    .build();
                row.set_use_markup(false);
                row.set_title(name);
                Self::ComboRow(row, values)
            }
            FieldKind::Bool { .. } => {
                let row = adw::SwitchRow::new();
                row.set_use_markup(false);
                row.set_title(name);
                Self::SwitchRow(row)
            }
            FieldKind::Secret => {
                let row = adw::PasswordEntryRow::new();
                row.set_use_markup(false);
                row.set_title(name);
                Self::PasswordRow(row)
            }
            FieldKind::Text { .. } | FieldKind::Choices { .. } => return None,
        })
    }

    /// Calls `activate` when Enter ends the entry of the field.
    pub(super) fn connect_activate(&self, activate: Rc<dyn Fn()>) {
        match self {
            Self::Line { entry, .. } | Self::Number(entry) => {
                entry.connect_activate(move |_| activate());
            }
            Self::Secret(entry) => {
                entry.connect_activate(move |_| activate());
            }
            Self::TextRow(row) | Self::NumberRow(row) => {
                row.connect_entry_activated(move |_| activate());
            }
            Self::PasswordRow(row) => {
                row.connect_entry_activated(move |_| activate());
            }
            _ => {}
        }
    }

    pub(super) fn is_password(&self) -> bool {
        matches!(self, Self::Secret(_) | Self::PasswordRow(_))
    }

    /// What goes into the row.
    pub(super) fn widget(&self) -> gtk::Widget {
        match self {
            Self::Line { widget, .. } | Self::Lines { widget, .. } => widget.clone(),
            Self::Number(entry) => entry.clone().upcast(),
            Self::Choice(dropdown, _) => dropdown.clone().upcast(),
            Self::Choices(list) => list.widget.clone().upcast(),
            Self::Switch(switch) => switch.clone().upcast(),
            Self::Secret(entry) => entry.clone().upcast(),
            Self::TextRow(row) | Self::NumberRow(row) => row.clone().upcast(),
            Self::ComboRow(row, _) => row.clone().upcast(),
            Self::SwitchRow(row) => row.clone().upcast(),
            Self::PasswordRow(row) => row.clone().upcast(),
        }
    }

    /// The widget that takes the focus, which the texts of the field belong
    /// to.
    pub(super) fn target(&self) -> gtk::Widget {
        match self {
            Self::Line { entry, .. } | Self::Number(entry) => entry.clone().upcast(),
            Self::Lines { view, .. } => view.clone().upcast(),
            Self::Choice(dropdown, _) => dropdown.clone().upcast(),
            Self::Choices(list) => list
                .search
                .clone()
                .map_or_else(|| list.list.clone().upcast(), Cast::upcast),
            Self::Switch(switch) => switch.clone().upcast(),
            Self::Secret(entry) => entry.clone().upcast(),
            Self::TextRow(_)
            | Self::NumberRow(_)
            | Self::ComboRow(..)
            | Self::SwitchRow(_)
            | Self::PasswordRow(_) => self.widget(),
        }
    }

    /// The widget that a screen reader lands on, for the help and errors of
    /// the field: in an entry row of libadwaita the text inside it.
    pub(super) fn described(&self) -> gtk::Widget {
        let delegate = match self {
            Self::TextRow(row) | Self::NumberRow(row) => row.delegate(),
            Self::PasswordRow(row) => row.delegate(),
            _ => None,
        };
        delegate.map_or_else(|| self.target(), Cast::upcast)
    }

    /// What was entered; `None` for an empty field.
    pub(super) fn value(&self) -> Option<Value> {
        match self {
            Self::Line { entry, .. } => text_value(&entry.text()),
            Self::Number(entry) => number_value(&entry.text()),
            Self::Lines { view, .. } => {
                let buffer = view.buffer();
                text_value(&buffer.text(&buffer.start_iter(), &buffer.end_iter(), false))
            }
            Self::Choice(dropdown, values) => values
                .get(dropdown.selected() as usize)
                .map(|value| value.clone().into()),
            Self::Choices(list) => Some(list.values().into()),
            Self::Switch(switch) => Some(switch.is_active().into()),
            Self::Secret(entry) => text_value(&entry.text()),
            Self::TextRow(row) => text_value(&row.text()),
            Self::NumberRow(row) => number_value(&row.text()),
            Self::ComboRow(row, values) => values
                .get(row.selected() as usize)
                .map(|value| value.clone().into()),
            Self::SwitchRow(row) => Some(row.is_active().into()),
            Self::PasswordRow(row) => text_value(&row.text()),
        }
    }

    /// Whether nothing was entered.
    pub(super) fn is_empty(&self) -> bool {
        self.value()
            .is_none_or(|value| value.as_array().is_some_and(Vec::is_empty))
    }

    /// Shows `value`; `None` empties the field.
    pub(super) fn set(&self, value: Option<&Value>) {
        let text = || match value {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Number(number)) => number.to_string(),
            _ => String::new(),
        };
        let set_entry = |entry: &gtk::Editable| {
            let text = text();
            // Not while it is the same: the cursor would jump.
            if entry.text() != text {
                entry.set_text(&text);
            }
        };
        match self {
            Self::Line { entry, .. } | Self::Number(entry) => set_entry(entry.upcast_ref()),
            Self::Secret(entry) => set_entry(entry.upcast_ref()),
            Self::Lines { view, .. } => view.buffer().set_text(&text()),
            Self::Choice(dropdown, values) => {
                let chosen = value
                    .and_then(Value::as_str)
                    .and_then(|chosen| values.iter().position(|value| value == chosen));
                dropdown.set_selected(u32::try_from(chosen.unwrap_or(0)).unwrap_or_default());
            }
            Self::Choices(list) => {
                let values: Vec<&str> = value
                    .and_then(Value::as_array)
                    .map(|values| values.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                list.set(&values);
            }
            Self::Switch(switch) => {
                switch.set_active(value.and_then(Value::as_bool).unwrap_or(false));
            }
            Self::TextRow(row) | Self::NumberRow(row) => set_entry(row.upcast_ref()),
            Self::PasswordRow(row) => set_entry(row.upcast_ref()),
            Self::ComboRow(row, values) => {
                let chosen = value
                    .and_then(Value::as_str)
                    .and_then(|chosen| values.iter().position(|value| value == chosen));
                row.set_selected(u32::try_from(chosen.unwrap_or(0)).unwrap_or_default());
            }
            Self::SwitchRow(row) => {
                row.set_active(value.and_then(Value::as_bool).unwrap_or(false));
            }
        }
    }

    pub(super) fn connect_changed(&self, changed: Rc<dyn Fn()>) {
        match self {
            Self::Line { entry, .. } | Self::Number(entry) => {
                entry.connect_changed(move |_| changed());
            }
            Self::Secret(entry) => {
                entry.connect_changed(move |_| changed());
            }
            Self::Lines { view, .. } => {
                view.buffer().connect_changed(move |_| changed());
            }
            Self::Choice(dropdown, _) => {
                dropdown.connect_selected_notify(move |_| changed());
            }
            Self::Choices(list) => list.connect_changed(changed),
            Self::Switch(switch) => {
                switch.connect_active_notify(move |_| changed());
            }
            Self::TextRow(row) | Self::NumberRow(row) => {
                row.connect_changed(move |_| changed());
            }
            Self::PasswordRow(row) => {
                row.connect_changed(move |_| changed());
            }
            Self::ComboRow(row, _) => {
                row.connect_selected_notify(move |_| changed());
            }
            Self::SwitchRow(row) => {
                row.connect_active_notify(move |_| changed());
            }
        }
    }
}

fn text_value(text: &str) -> Option<Value> {
    (!text.is_empty()).then(|| text.into())
}

fn number_value(text: &str) -> Option<Value> {
    let text = text.trim();
    // What is no number stays a text, which no number field takes.
    text.parse::<i64>()
        .map(Value::from)
        .ok()
        .or_else(|| text_value(text))
}

fn entry() -> gtk::Entry {
    let entry = gtk::Entry::new();
    entry.set_hexpand(true);
    // Narrow windows: the text scrolls.
    entry.set_width_chars(8);
    entry
}

/// An entry with a button joined to it.
fn linked(entry: &gtk::Entry, button: &impl IsA<gtk::Widget>) -> gtk::Widget {
    let widget = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    widget.add_css_class("linked");
    widget.append(entry);
    widget.append(button);
    widget.upcast()
}

/// The path of a file, or of a `folder`, with the button of the system's
/// chooser (the portal's, where there is one).
fn path(folder: bool, refused: Refused) -> Control {
    let entry = entry();
    let (icon, tip) = if folder {
        ("folder-open-symbolic", gettext("Choose a folder"))
    } else {
        ("document-open-symbolic", gettext("Choose a file"))
    };
    let button = gtk::Button::from_icon_name(icon);
    button.set_widget_name("plugin-form-browse");
    button.set_tooltip_text(Some(&tip));
    crate::a11y::label(&button, &tip);
    let weak = entry.downgrade();
    button.connect_clicked(move |button| {
        if let Some(entry) = weak.upgrade() {
            choose(button, &entry, folder, &tip, Rc::clone(&refused));
        }
    });
    Control::Line {
        widget: linked(&entry, &button),
        entry,
    }
}

/// Where a chooser starts.
#[derive(Debug, PartialEq, Eq)]
enum Start<'a> {
    Folder(&'a std::path::Path),
    File(&'a std::path::Path),
}

/// Where the chooser starts for the path in a field. A field may name what does
/// not exist yet, such as a folder to be made, and the chooser of the desktop
/// reports that as an error: it starts in the nearest folder above instead.
fn chooser_start(current: &std::path::Path, folder: bool) -> Option<Start<'_>> {
    if !current.is_absolute() {
        return None;
    }
    if !folder && current.is_file() {
        return Some(Start::File(current));
    }
    current
        .ancestors()
        .find(|path| path.is_dir())
        .map(Start::Folder)
}

/// Opens the chooser; it closes with the form.
fn choose(button: &gtk::Button, entry: &gtk::Entry, folder: bool, title: &str, refused: Refused) {
    let chooser = gtk::FileDialog::builder().title(title).modal(true).build();
    match chooser_start(std::path::Path::new(entry.text().as_str()), folder) {
        Some(Start::Folder(path)) => {
            chooser.set_initial_folder(Some(&gio::File::for_path(path)));
        }
        Some(Start::File(path)) => chooser.set_initial_file(Some(&gio::File::for_path(path))),
        None => {}
    }
    let window = button.root().and_downcast::<gtk::Window>();
    let cancel = gio::Cancellable::new();
    let closing = cancel.clone();
    let unmapped = button.connect_unmap(move |_| closing.cancel());
    let weak = entry.downgrade();
    let asking = button.downgrade();
    let unmapped = std::cell::Cell::new(Some(unmapped));
    let quiet = TooltipAway::of(button);
    let done = move |result: Result<gio::File, glib::Error>| {
        drop(quiet);
        if let (Some(button), Some(handler)) = (asking.upgrade(), unmapped.take()) {
            button.disconnect(handler);
        }
        // An error: the user closed the chooser, or the form did.
        let (Ok(file), Some(entry)) = (result, weak.upgrade()) else {
            return;
        };
        match chosen(&file) {
            Ok(path) => {
                entry.set_text(&path);
                entry.set_position(-1);
                entry.grab_focus_without_selecting();
            }
            Err(why) => refused(why),
        }
    };
    if folder {
        chooser.select_folder(window.as_ref(), Some(&cancel), done);
    } else {
        chooser.open(window.as_ref(), Some(&cancel), done);
    }
}

/// The path of a chosen file as a plugin can get it, or why it cannot.
pub(crate) fn chosen(file: &gio::File) -> Result<String, String> {
    let path = file
        .path()
        .ok_or_else(|| gettext("Choose something on this computer."))?;
    path.into_os_string()
        .into_string()
        .map_err(|_| gettext("This path is not valid Unicode, so it cannot be sent to the plugin."))
}

/// `YYYY-MM-DD`, typed or chosen in a calendar.
fn date() -> Control {
    let entry = entry();
    // Translators: how a date is typed; the order of the parts stays.
    entry.set_placeholder_text(Some(&gettext("Year-month-day")));
    let calendar = gtk::Calendar::new();
    let popover = gtk::Popover::new();
    popover.set_child(Some(&calendar));
    let button = gtk::MenuButton::new();
    button.set_icon_name("x-office-calendar-symbolic");
    button.set_popover(Some(&popover));
    let tip = gettext("Choose a date");
    button.set_tooltip_text(Some(&tip));
    crate::a11y::label(&button, &tip);
    crate::a11y::label(&calendar, &tip);

    // Set while the calendar is moved to the date of the entry.
    let moving = Rc::new(std::cell::Cell::new(false));
    let weak = entry.downgrade();
    let shown = Rc::clone(&moving);
    popover.connect_map({
        let calendar = calendar.downgrade();
        move |_| {
            let (Some(entry), Some(calendar)) = (weak.upgrade(), calendar.upgrade()) else {
                return;
            };
            if let Some(date) = date_time(&entry.text()) {
                shown.set(true);
                calendar.select_day(&date);
                shown.set(false);
            }
        }
    });
    let weak = entry.downgrade();
    let write = move |calendar: &gtk::Calendar| {
        if let Some(entry) = weak.upgrade()
            && let Ok(text) = calendar.date().format("%Y-%m-%d")
        {
            entry.set_text(&text);
        }
    };
    let selected = write.clone();
    calendar.connect_day_selected(move |calendar| {
        if !moving.get() {
            selected(calendar);
        }
    });
    // A click on a day, or Enter, takes the day and ends the choice, also
    // the day that was selected when the calendar opened.
    let click = gtk::GestureClick::new();
    click.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = popover.downgrade();
    let clicked = write.clone();
    click.connect_released(move |click, _, x, y| {
        let Some(calendar) = click.widget().and_downcast::<gtk::Calendar>() else {
            return;
        };
        let day = calendar
            .pick(x, y, gtk::PickFlags::DEFAULT)
            .is_some_and(|hit| hit.has_css_class("day-number"));
        if day && let Some(popover) = weak.upgrade() {
            let clicked = clicked.clone();
            // After the calendar has selected the day.
            glib::idle_add_local_once(move || {
                clicked(&calendar);
                popover.popdown();
            });
        }
    });
    calendar.add_controller(click);
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = popover.downgrade();
    keys.connect_key_pressed(move |keys, key, _, _| {
        use gtk::gdk::Key;
        if matches!(key, Key::Return | Key::KP_Enter | Key::ISO_Enter)
            && let Some(calendar) = keys.widget().and_downcast::<gtk::Calendar>()
            && let Some(popover) = weak.upgrade()
        {
            write(&calendar);
            popover.popdown();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    calendar.add_controller(keys);
    Control::Line {
        widget: linked(&entry, &button),
        entry,
    }
}

/// The day `text` names, when it is one.
fn date_time(text: &str) -> Option<glib::DateTime> {
    if !is_date(text) {
        return None;
    }
    let mut parts = text.split('-').map(str::parse::<i32>);
    let mut next = || parts.next()?.ok();
    glib::DateTime::from_local(next()?, next()?, next()?, 12, 0, 0.0).ok()
}

/// A box of `lines` lines. Tab leaves it, Enter starts a new line.
fn text_box(lines: u8) -> Control {
    let view = gtk::TextView::new();
    view.set_accepts_tab(false);
    view.set_wrap_mode(gtk::WrapMode::WordChar);
    view.set_left_margin(6);
    view.set_right_margin(6);
    view.set_top_margin(6);
    view.set_bottom_margin(6);
    let line = view.create_pango_layout(Some("Ag")).pixel_size().1;
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_height(line * i32::from(lines) + 12)
        .child(&view)
        .build();
    scroller.set_focusable(false);
    scroller.add_css_class("card");
    Control::Lines {
        widget: scroller.upcast(),
        view,
    }
}

/// A drop-down of `labels`, searchable when long. What is chosen is cut short
/// in the button and shown in full in the list.
fn drop_down(labels: &[String]) -> gtk::DropDown {
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let model = gtk::StringList::new(&labels);
    let expression = gtk::PropertyExpression::new(
        gtk::StringObject::static_type(),
        None::<gtk::Expression>,
        "string",
    );
    let dropdown = gtk::DropDown::new(Some(model), Some(expression));
    dropdown.set_enable_search(labels.len() >= SEARCHED_FROM);
    dropdown.set_search_match_mode(gtk::StringFilterMatchMode::Substring);
    dropdown.set_factory(Some(&label_factory(false)));
    dropdown.set_list_factory(Some(&label_factory(true)));
    dropdown
}

fn label_factory(in_list: bool) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let label = gtk::Label::new(None);
        label.set_xalign(0.0);
        label.set_hexpand(true);
        if in_list {
            label.set_wrap(true);
            label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            label.set_max_width_chars(30);
        } else {
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.set_width_chars(8);
        }
        item.set_child(Some(&label));
    });
    factory.connect_bind(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>()
            && let Some(label) = item.child().and_downcast::<gtk::Label>()
            && let Some(choice) = item.item().and_downcast::<gtk::StringObject>()
        {
            label.set_label(&choice.string());
        }
    });
    factory
}

#[cfg(test)]
mod tests {
    use super::{Start, chooser_start};

    #[test]
    fn a_chooser_starts_at_what_exists() {
        let dir = std::env::temp_dir().join(format!("lcmd-chooser-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temporary folder");
        let top = dir.as_path();
        let file = top.join("a.txt");
        std::fs::write(&file, "").expect("a file");
        let missing = top.join("small/smaller");

        assert_eq!(chooser_start(top, true), Some(Start::Folder(top)));
        assert_eq!(chooser_start(&missing, true), Some(Start::Folder(top)));
        assert_eq!(chooser_start(&file, false), Some(Start::File(&file)));
        assert_eq!(chooser_start(&missing, false), Some(Start::Folder(top)));
        assert_eq!(chooser_start(&file, true), Some(Start::Folder(top)));
        assert_eq!(chooser_start("small".as_ref(), true), None);
        std::fs::remove_dir_all(top).expect("the temporary folder is removed");
    }
}
