//! The builder of a plugin's form: a row for each field, with its label, help
//! and error, in boxed lists by group. It shows and hides fields and moves
//! defaults as the protocol says, and gives what was entered.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use lcmd_core::plugins::clean_text;
use lcmd_core::plugins::protocol::form::{
    Field, FieldKind, Group, SettingProblem, TextHint, Values, check_answers, default_value, shown,
};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::control::Control;
use crate::i18n::{Fill as _, gettext};

/// What a form is made of.
pub(crate) struct FormContent<'a> {
    /// The plugin, named under each password.
    pub(crate) plugin: &'a str,
    pub(crate) language: &'a str,
    pub(crate) fields: &'a [Field],
    pub(crate) groups: &'a [Group],
    /// What the fields hold at first: an empty text is an empty field, and a
    /// field without a value has its default.
    pub(crate) values: &'a Values,
    /// What is wrong with fields, by their keys.
    pub(crate) errors: &'a BTreeMap<String, String>,
}

struct Row {
    widget: adw::PreferencesRow,
    control: Control,
    help: Vec<gtk::Label>,
    error: gtk::Label,
    /// The user has put something into it: no default replaces it.
    touched: Cell<bool>,
    /// The group that must be opened to show it.
    expander: Option<adw::ExpanderRow>,
}

struct Section {
    widget: adw::PreferencesGroup,
    /// The places of its rows in [`Inner::rows`].
    rows: Vec<usize>,
}

type Changed = Rc<dyn Fn(&str)>;

struct Inner {
    widget: gtk::Box,
    fields: Vec<Field>,
    labels: Vec<String>,
    rows: Vec<Row>,
    sections: Vec<Section>,
    /// Set while the form itself puts values into the fields.
    updating: Cell<bool>,
    changed: RefCell<Vec<Changed>>,
}

/// The form. Whoever shows [`FieldForm::widget`] keeps this as long.
#[derive(Clone)]
pub(crate) struct FieldForm(Rc<Inner>);

fn wrapped(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label
}

/// Relates `control` to its help and, while it shows, its error.
fn describe(target: &gtk::Widget, help: &[gtk::Label], error: &gtk::Label) {
    let mut texts: Vec<&gtk::Accessible> = help.iter().map(Cast::upcast_ref).collect();
    if error.get_visible() {
        texts.push(error.upcast_ref());
    }
    if texts.is_empty() {
        target.reset_relation(gtk::AccessibleRelation::DescribedBy);
    } else {
        target.update_relation(&[gtk::accessible::Relation::DescribedBy(&texts)]);
    }
}

impl Row {
    fn new(field: &Field, label: &str, content: &FormContent, weak: &Weak<Inner>) -> Self {
        let error = wrapped("");
        error.add_css_class("error");
        error.add_css_class("caption");
        error.set_widget_name("plugin-field-error");
        error.set_visible(false);
        let refused = {
            let weak = weak.clone();
            let key = field.key.clone();
            Rc::new(move |why: String| {
                if let Some(inner) = weak.upgrade() {
                    FieldForm(inner).show_error(&key, &why);
                }
            })
        };
        let control = Control::new(field, label, content.language, refused);
        let target = control.target();

        let title = wrapped(label);
        // The search of a long list keeps its own name; the list has this one.
        if !matches!(&control, Control::Choices(list) if list.search.is_some()) {
            title.set_mnemonic_widget(Some(&target));
            // After the mnemonic: a drop-down is named by what it shows
            // otherwise.
            crate::a11y::label(&target, label);
        }
        if field.required {
            target.update_property(&[gtk::accessible::Property::Required(true)]);
        }

        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        body.add_css_class("plugin-field");
        if matches!(control, Control::Switch(_)) {
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            title.set_hexpand(true);
            line.append(&title);
            line.append(&control.widget());
            body.append(&line);
        } else {
            body.append(&title);
            body.append(&control.widget());
        }

        let mut help = Vec::new();
        let mut note = |text: &str| {
            let label = wrapped(text);
            label.add_css_class("dim-label");
            label.add_css_class("caption");
            body.append(&label);
            help.push(label);
        };
        if let Some(text) = field.help_in(content.language) {
            note(&clean_text(text));
        }
        if field.kind == FieldKind::Secret {
            // Translators: under a password field; {plugin} is the name of a plugin.
            note(
                &gettext("Sent to the plugin “{plugin}”.")
                    .fill(&[("plugin", &clean_text(content.plugin))]),
            );
        }
        body.append(&error);
        describe(&target, &help, &error);

        let row = adw::PreferencesRow::new();
        row.set_activatable(false);
        row.set_focusable(false);
        row.set_widget_name(&format!("plugin-field-{}", field.key));
        row.set_child(Some(&body));
        Self {
            widget: row,
            control,
            help,
            error,
            touched: Cell::new(false),
            expander: None,
        }
    }

    fn set_error(&self, text: Option<&str>) {
        let target = self.control.target();
        self.error.set_label(text.unwrap_or_default());
        self.error.set_visible(text.is_some());
        if text.is_some() {
            target.add_css_class("error");
            target.update_state(&[gtk::accessible::State::Invalid(
                gtk::AccessibleInvalidState::True,
            )]);
            target.update_relation(&[gtk::accessible::Relation::ErrorMessage(&[self
                .error
                .upcast_ref()])]);
        } else {
            target.remove_css_class("error");
            target.reset_state(gtk::AccessibleState::Invalid);
            target.reset_relation(gtk::AccessibleRelation::ErrorMessage);
        }
        describe(&target, &self.help, &self.error);
    }
}

/// The boxed lists: the fields of a group together, where its first one is,
/// and fields without a group as they come.
fn sections(content: &FormContent, rows: &mut [Row], widget: &gtk::Box) -> Vec<Section> {
    let mut sections: Vec<Section> = Vec::new();
    let mut groups: BTreeMap<&str, (usize, Option<adw::ExpanderRow>)> = BTreeMap::new();
    let mut plain: Option<usize> = None;
    for (index, field) in content.fields.iter().enumerate() {
        let group = field
            .group
            .as_deref()
            .and_then(|id| content.groups.iter().find(|group| group.id == id));
        let (section, expander) = if let Some(group) = group {
            plain = None;
            groups
                .entry(group.id.as_str())
                .or_insert_with(|| {
                    let section = adw::PreferencesGroup::new();
                    let title = clean_text(group.label_in(content.language));
                    let expander = group.advanced.then(|| {
                        let expander = adw::ExpanderRow::new();
                        expander.set_use_markup(false);
                        expander.set_title(&title);
                        section.add(&expander);
                        expander
                    });
                    if expander.is_none() {
                        // The title of a group is read as markup.
                        section.set_title(&glib::markup_escape_text(&title));
                    }
                    widget.append(&section);
                    sections.push(Section {
                        widget: section,
                        rows: Vec::new(),
                    });
                    (sections.len() - 1, expander)
                })
                .clone()
        } else {
            let section = *plain.get_or_insert_with(|| {
                let section = adw::PreferencesGroup::new();
                widget.append(&section);
                sections.push(Section {
                    widget: section,
                    rows: Vec::new(),
                });
                sections.len() - 1
            });
            (section, None)
        };
        match &expander {
            Some(expander) => expander.add_row(&rows[index].widget),
            None => sections[section].widget.add(&rows[index].widget),
        }
        rows[index].expander = expander;
        sections[section].rows.push(index);
    }
    sections
}

impl FieldForm {
    pub(crate) fn new(content: &FormContent) -> Self {
        let labels: Vec<String> = content
            .fields
            .iter()
            .map(|field| clean_text(field.label_in(content.language)))
            .collect();
        let form = Self(Rc::new_cyclic(|weak| {
            let widget = gtk::Box::new(gtk::Orientation::Vertical, 12);
            let mut rows: Vec<Row> = content
                .fields
                .iter()
                .zip(&labels)
                .map(|(field, label)| Row::new(field, label, content, weak))
                .collect();
            let sections = sections(content, &mut rows, &widget);
            Inner {
                widget,
                fields: content.fields.to_vec(),
                labels: labels.clone(),
                rows,
                sections,
                updating: Cell::new(false),
                changed: RefCell::default(),
            }
        }));
        form.fill(content.values);
        for (index, row) in form.0.rows.iter().enumerate() {
            let weak = Rc::downgrade(&form.0);
            row.control.connect_changed(Rc::new(move || {
                if let Some(inner) = weak.upgrade() {
                    FieldForm(inner).edited(index);
                }
            }));
        }
        for (key, error) in content.errors {
            form.show_error(key, &clean_text(error));
        }
        form
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.0.widget
    }

    /// Calls `changed` with the key of each field the user changes, once the
    /// rest of the form has followed.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "for the settings page of a plugin")
    )]
    pub(crate) fn connect_changed(&self, changed: impl Fn(&str) + 'static) {
        self.0.changed.borrow_mut().push(Rc::new(changed));
    }

    /// What the fields hold, hidden ones too, without the empty ones; a
    /// password among them.
    pub(crate) fn values(&self) -> Values {
        self.0
            .fields
            .iter()
            .zip(&self.0.rows)
            .filter_map(|(field, row)| Some((field.key.clone(), row.control.value()?)))
            .collect()
    }

    /// Puts the first values into the fields: the given ones, else the
    /// defaults.
    fn fill(&self, values: &Values) {
        let inner = &self.0;
        inner.updating.set(true);
        // In order: a default looks only at the fields above.
        for (field, row) in inner.fields.iter().zip(&inner.rows) {
            let default = default_value(&inner.fields, &field.key, &self.values());
            let given = values.get(&field.key);
            row.control.set(given.or(default.as_ref()));
            // A value that is not the default is the user's: it stays.
            row.touched
                .set(given.is_some() && given != default.as_ref());
        }
        inner.updating.set(false);
        self.show_fields();
    }

    /// The user changed the field at `index`.
    fn edited(&self, index: usize) {
        let inner = &self.0;
        if inner.updating.get() {
            return;
        }
        let row = &inner.rows[index];
        row.touched.set(true);
        row.set_error(None);
        inner.updating.set(true);
        for (field, row) in inner.fields.iter().zip(&inner.rows) {
            if !field.default_when.is_empty() && !row.touched.get() {
                let default = default_value(&inner.fields, &field.key, &self.values());
                row.control.set(default.as_ref());
            }
        }
        inner.updating.set(false);
        self.show_fields();
        let changed = inner.changed.borrow().clone();
        for changed in changed {
            changed(&inner.fields[index].key);
        }
    }

    /// Shows the fields whose condition holds.
    fn show_fields(&self) {
        let inner = &self.0;
        let values = self.values();
        let shown = shown(&inner.fields, &values);
        for (field, row) in inner.fields.iter().zip(&inner.rows) {
            row.widget.set_visible(shown.contains(field.key.as_str()));
        }
        for section in &inner.sections {
            let any = section
                .rows
                .iter()
                .any(|&index| shown.contains(inner.fields[index].key.as_str()));
            section.widget.set_visible(any);
        }
    }

    fn row(&self, key: &str) -> Option<&Row> {
        let index = self.0.fields.iter().position(|field| field.key == key)?;
        self.0.rows.get(index)
    }

    /// Says `text` at the field `key`, opening its group.
    pub(crate) fn show_error(&self, key: &str, text: &str) {
        if let Some(row) = self.row(key) {
            row.set_error(Some(text));
            if let Some(expander) = &row.expander {
                expander.set_expanded(true);
            }
        }
    }

    /// The shown errors, each with the label of its field.
    pub(crate) fn errors(&self) -> Vec<String> {
        self.0
            .rows
            .iter()
            .zip(&self.0.labels)
            .filter(|(row, _)| row.widget.get_visible() && row.error.get_visible())
            .map(|(row, label)| format!("{label}: {}", row.error.label()))
            .collect()
    }

    /// The answers when they fit the form ([`check_answers`]); else the first
    /// field that does not is marked, and the widget to focus returned.
    pub(crate) fn check(&self) -> Result<Values, Option<gtk::Widget>> {
        let values = self.values();
        match check_answers(&self.0.fields, &values) {
            Ok(answers) => Ok(answers),
            Err((field, problem)) => {
                let text = problem_text(field, problem, &self.0.fields, &self.0.labels);
                self.show_error(&field.key, &text);
                Err(self.row(&field.key).map(|row| row.control.target()))
            }
        }
    }

    /// Where the form starts: the first field with an error, else the first
    /// empty one, else the first.
    pub(crate) fn first_focus(&self) -> Option<gtk::Widget> {
        let in_view = |row: &&Row| {
            row.widget.get_visible()
                && row
                    .expander
                    .as_ref()
                    .is_none_or(adw::ExpanderRow::is_expanded)
        };
        let rows = || self.0.rows.iter().filter(in_view);
        rows()
            .find(|row| row.error.get_visible())
            .or_else(|| rows().find(|row| row.control.is_empty()))
            .or_else(|| rows().next())
            .map(|row| row.control.target())
    }

    /// Empties the password fields.
    pub(crate) fn clear_passwords(&self) {
        self.0.updating.set(true);
        for row in &self.0.rows {
            if matches!(row.control, Control::Secret(_)) {
                row.control.set(None);
            }
        }
        self.0.updating.set(false);
    }
}

/// lcmd's words for a value of `field` that does not fit.
fn problem_text(
    field: &Field,
    problem: SettingProblem,
    fields: &[Field],
    labels: &[String],
) -> String {
    let label = fields
        .iter()
        .position(|other| other.key == field.key)
        .and_then(|index| labels.get(index))
        .cloned()
        .unwrap_or_default();
    let named = |text: String| text.fill(&[("field", &label)]);
    match (&field.kind, problem) {
        (FieldKind::Choices { .. }, SettingProblem::Missing) => {
            // Translators: {field} is the label of a list with check boxes.
            named(gettext("Choose at least one entry of “{field}”."))
        }
        (_, SettingProblem::Missing) => {
            // Translators: {field} is the label of a field of a form.
            named(gettext("Enter “{field}”."))
        }
        (FieldKind::Number { min, max, .. }, SettingProblem::Invalid)
            if *min > i64::MIN || *max < i64::MAX =>
        {
            // Translators: {field} is the label of a number field, {min} and {max} its limits.
            gettext("“{field}” must be a whole number from {min} to {max}.").fill(&[
                ("field", &label),
                ("min", &min.to_string()),
                ("max", &max.to_string()),
            ])
        }
        (
            FieldKind::Text {
                hint: TextHint::Date,
                ..
            },
            SettingProblem::Invalid,
        ) => {
            // Translators: {field} is the label of a field for a date.
            named(gettext(
                "“{field}” must be a date as year-month-day, such as 2026-01-31.",
            ))
        }
        (_, SettingProblem::Invalid) => {
            // Translators: {field} is the label of a field of a form.
            named(gettext("“{field}” is not valid."))
        }
    }
}
