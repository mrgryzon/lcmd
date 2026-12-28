//! The `appearance.fonts.*` settings: applying the configured fonts live and the
//! font picker (search, Sans/Serif/Monospace filter, per-family preview).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Mutex, PoisonError};

use gtk::pango;
use gtk::prelude::*;
use lcmd_core::fonts::{self, FontCategory, FontSpec};
use lcmd_core::n_;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::i18n::{Fill, gettext, pgettext};

/// Style class of the widgets whose text uses the file-list font.
pub const FILE_LIST_CLASS: &str = "lcmd-file-list";
/// Style class of the viewer's text and hex views.
pub const VIEWER_CLASS: &str = "lcmd-viewer-text";

/// An interface part with its own font setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontTarget {
    FileList,
    Viewer,
    Terminal,
    Interface,
}

impl FontTarget {
    pub const ALL: [Self; 4] = [
        Self::FileList,
        Self::Viewer,
        Self::Terminal,
        Self::Interface,
    ];

    fn index(self) -> usize {
        self as usize
    }

    /// Config key of the setting.
    pub fn key(self) -> &'static str {
        match self {
            Self::FileList => "appearance.fonts.file_list",
            Self::Viewer => "appearance.fonts.viewer",
            Self::Terminal => "appearance.fonts.terminal",
            Self::Interface => "appearance.fonts.interface",
        }
    }

    pub fn title(self) -> String {
        match self {
            Self::FileList => gettext("File list font"),
            Self::Viewer => gettext("Viewer font"),
            Self::Terminal => gettext("Terminal and command line font"),
            Self::Interface => gettext("Path bar and status bar font"),
        }
    }

    fn tooltip(self) -> String {
        match self {
            Self::FileList => gettext(
                "Full, Brief, Thumbnails and Branch views, column headers and inline rename",
            ),
            Self::Viewer => gettext("Text and hex views of the viewer (F3) and quick view"),
            Self::Terminal => gettext("The terminal panel and the command line"),
            Self::Interface => gettext("The path bar and the status line of each panel"),
        }
    }

    /// Selectors the font is applied to by CSS.
    fn selector(self) -> &'static str {
        match self {
            Self::FileList => ".lcmd-file-list",
            Self::Viewer => ".lcmd-viewer-text",
            Self::Terminal => ".lcmd-command-line",
            Self::Interface => ".panel-navigation, .panel-status",
        }
    }

    /// Settings whose system default is the system monospace font.
    pub fn defaults_to_monospace(self) -> bool {
        matches!(self, Self::Viewer | Self::Terminal)
    }

    /// Index of the picker's initially selected filter.
    fn initial_filter(self) -> usize {
        if self.defaults_to_monospace() { 3 } else { 0 }
    }
}

static ACTIVE: Mutex<[Option<FontSpec>; 4]> = Mutex::new([None, None, None, None]);

thread_local! {
    static PROVIDERS: RefCell<[Option<gtk::CssProvider>; 4]> =
        const { RefCell::new([None, None, None, None]) };
}

/// The configured font of `target`; `None` for the system default.
pub fn active(target: FontTarget) -> Option<FontSpec> {
    ACTIVE.lock().unwrap_or_else(PoisonError::into_inner)[target.index()].clone()
}

/// Applies the font setting of `target` live. CSS covers widgets carrying the
/// target's class; the terminal widget needs [`terminal_description`] as well.
pub fn apply(target: FontTarget, spec: &FontSpec) {
    let spec = Some(spec.clone()).filter(|spec| !spec.is_unset());
    ACTIVE.lock().unwrap_or_else(PoisonError::into_inner)[target.index()].clone_from(&spec);
    // The system default of the monospace targets is the `monospace` family
    // (set here rather than by a theme class, which out-ranks it on text views).
    let monospace = target.defaults_to_monospace();
    let declarations = match &spec {
        Some(spec) if !spec.is_system_default() => Some(spec.css_declarations(monospace)),
        _ if monospace => {
            let size = spec.as_ref().and_then(|spec| spec.size);
            Some(FontSpec::new("monospace", size).css_declarations(true))
        }
        _ => spec.as_ref().map(|spec| spec.css_declarations(false)),
    };
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    PROVIDERS.with(|slots| {
        let mut slots = slots.borrow_mut();
        if let Some(previous) = slots[target.index()].take() {
            gtk::style_context_remove_provider_for_display(&display, &previous);
        }
        if let Some(declarations) = declarations {
            let provider = gtk::CssProvider::new();
            provider.load_from_string(&format!("{} {{ {declarations} }}", target.selector()));
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                crate::appearance::skins::priority(gtk::STYLE_PROVIDER_PRIORITY_APPLICATION),
            );
            slots[target.index()] = Some(provider);
        }
    });
}

fn description_of(
    spec: &FontSpec,
    base: pango::FontDescription,
    monospace: bool,
) -> pango::FontDescription {
    let mut description = base;
    if !spec.is_system_default() {
        description.set_family(&spec.family_list(monospace));
    }
    if let Some(size) = spec.size {
        #[allow(clippy::cast_possible_truncation)]
        description.set_size((size * f64::from(pango::SCALE)).round() as i32);
    }
    description
}

/// The configured terminal font for `vte::Terminal::set_font`; `None` is the
/// system default.
#[cfg(embedded_terminal)]
pub fn terminal_description() -> Option<pango::FontDescription> {
    active(FontTarget::Terminal)
        .map(|spec| description_of(&spec, pango::FontDescription::new(), true))
}

/// The font description file-list text is drawn with: the desktop font with
/// the configured family and size laid over it.
fn file_list_description() -> pango::FontDescription {
    let base = gtk::Settings::default()
        .and_then(|settings| settings.gtk_font_name())
        .map(|name| pango::FontDescription::from_string(&name))
        .unwrap_or_default();
    match active(FontTarget::FileList) {
        Some(spec) => description_of(&spec, base, false),
        None => base,
    }
}

/// Makes `layout` (created from a file-list widget) measure with the file-list
/// font even before GTK has re-resolved the widget's CSS.
pub fn adjust_file_list_layout(layout: &pango::Layout) {
    layout.set_font_description(Some(&file_list_description()));
}

fn system_size() -> f64 {
    let size = gtk::Settings::default()
        .and_then(|settings| settings.gtk_font_name())
        .map_or(0, |name| pango::FontDescription::from_string(&name).size());
    if size > 0 {
        f64::from(size) / f64::from(pango::SCALE)
    } else {
        11.0
    }
}

/// A row of the picker: `family` is empty for "System default".
struct Choice {
    family: String,
    category: Option<FontCategory>,
    label: String,
}

fn installed_choices(widget: &impl IsA<gtk::Widget>) -> Vec<Choice> {
    let mut choices = vec![
        Choice {
            family: String::new(),
            category: None,
            label: gettext("From the skin"),
        },
        Choice {
            family: fonts::SYSTEM_FAMILY.to_owned(),
            category: None,
            label: gettext("System default"),
        },
    ];
    choices.extend(fonts::GENERIC_FAMILIES.iter().map(|family| Choice {
        family: (*family).to_owned(),
        category: Some(fonts::classify(family, *family == "Monospace")),
        // Translators: {family} is a generic font family name such as "Serif" or "Monospace".
        label: gettext("{family} (generic)").fill(&[("family", family)]),
    }));
    let mut families: Vec<(String, bool)> = widget
        .pango_context()
        .list_families()
        .iter()
        .map(|family| (family.name().to_string(), family.is_monospace()))
        .collect();
    families.sort_by_key(|(name, _)| name.to_lowercase());
    families.dedup_by(|a, b| a.0 == b.0);
    // The generic entries above already stand for these; `system-ui` is a
    // virtual family that is just the desktop font.
    families.retain(|(name, _)| {
        !name.eq_ignore_ascii_case("system-ui")
            && !fonts::GENERIC_FAMILIES
                .iter()
                .any(|generic| generic.eq_ignore_ascii_case(name))
    });
    choices.extend(families.into_iter().map(|(name, mono)| Choice {
        category: Some(fonts::classify(&name, mono)),
        label: name.clone(),
        family: name,
    }));
    choices
}

fn font_attributes(family: &str, size: Option<f64>) -> pango::AttrList {
    let mut description = pango::FontDescription::new();
    if !family.is_empty() {
        description.set_family(family);
    }
    if let Some(size) = size {
        #[allow(clippy::cast_possible_truncation)]
        description.set_size((size * f64::from(pango::SCALE)).round() as i32);
    }
    let attributes = pango::AttrList::new();
    attributes.insert(pango::AttrFontDesc::new(&description));
    attributes
}

const FILTERS: [(&str, Option<FontCategory>); 4] = [
    (n_!("All"), None),
    (n_!("Sans-serif"), Some(FontCategory::Sans)),
    (n_!("Serif"), Some(FontCategory::Serif)),
    (n_!("Monospace"), Some(FontCategory::Monospace)),
];

/// The picker dialog. `on_choose` receives the chosen font ("From the skin" has
/// an empty family). Typing searches, Up/Down move, Enter chooses, Esc cancels.
#[allow(clippy::too_many_lines)]
pub fn present_picker(
    parent: &impl IsA<gtk::Widget>,
    title: &str,
    current: &FontSpec,
    initial_filter: usize,
    on_choose: impl Fn(FontSpec) + 'static,
) -> adw::Dialog {
    let choices = Rc::new(installed_choices(parent));
    let current_spec = Some(current).filter(|spec| !spec.is_unset());
    let filter_index = Rc::new(Cell::new(initial_filter.min(FILTERS.len() - 1)));

    let dialog = adw::Dialog::new();
    dialog.set_title(title);
    dialog.set_content_width(crate::dialogs::dialog_defaults::WIDE_FORM_WIDTH);
    dialog.set_content_height(620);
    dialog.set_follows_content_size(false);

    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some(&gettext("Search fonts")));
    search.set_hexpand(true);
    crate::a11y::label(&search, &gettext("Search fonts"));

    let filters = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    filters.add_css_class("linked");
    filters.set_halign(gtk::Align::Center);
    let mut group: Option<gtk::ToggleButton> = None;
    let mut buttons = Vec::new();
    for (index, (label, _)) in FILTERS.iter().enumerate() {
        let button = gtk::ToggleButton::with_label(&gettext(label));
        button.set_focus_on_click(false);
        if let Some(group) = &group {
            button.set_group(Some(group));
        } else {
            group = Some(button.clone());
        }
        button.set_active(index == filter_index.get());
        filters.append(&button);
        buttons.push(button);
    }

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.set_activate_on_single_click(false);
    list.add_css_class("navigation-sidebar");
    crate::a11y::label(&list, &gettext("Fonts"));
    for choice in choices.iter() {
        let label = gtk::Label::new(Some(&choice.label));
        label.set_xalign(0.0);
        label.set_margin_top(4);
        label.set_margin_bottom(4);
        label.set_ellipsize(pango::EllipsizeMode::End);
        if choice.category.is_some() {
            label.set_attributes(Some(&font_attributes(&choice.family, Some(15.0))));
        }
        list.append(&label);
    }
    let scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&list)
        .build();

    let size = gtk::SpinButton::with_range(fonts::MIN_SIZE, fonts::MAX_SIZE, 0.5);
    size.set_digits(1);
    crate::a11y::label(&size, &gettext("Font size"));
    // Rounded to the digits shown, so that only the user changes the value.
    let shown = current_spec
        .and_then(|spec| spec.size)
        .unwrap_or_else(system_size);
    size.set_value((shown * 10.0).round() / 10.0);
    // "From the skin" and "System default" keep a size only if one was chosen.
    let size_chosen =
        Rc::new(Cell::new(current_spec.is_some_and(|spec| {
            spec.size.is_some() && !spec.has_own_family()
        })));
    let size_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let size_label = gtk::Label::new(Some(&pgettext("font size label", "Size")));
    size_label.set_hexpand(true);
    size_label.set_xalign(0.0);
    size_row.append(&size_label);
    size_row.append(&size);

    // Translators: a sample text to preview fonts; a pangram in your language, with digits.
    let sample = gtk::Label::new(Some(&gettext(
        "The quick brown fox jumps over the lazy dog 0123456789 Il1O0",
    )));
    sample.set_wrap(true);
    sample.set_xalign(0.0);
    sample.set_selectable(false);
    sample.set_margin_top(6);
    sample.set_margin_bottom(6);

    let selected_family = {
        let list = list.clone();
        let choices = choices.clone();
        move || -> Option<String> {
            let row = list.selected_row()?;
            choices
                .get(usize::try_from(row.index()).ok()?)
                .map(|choice| choice.family.clone())
        }
    };
    let update_sample = {
        let sample = sample.clone();
        let size = size.clone();
        let selected_family = selected_family.clone();
        let size_chosen = size_chosen.clone();
        move || {
            let family = selected_family().unwrap_or_default();
            if family.is_empty() || family == fonts::SYSTEM_FAMILY {
                let size = size_chosen.get().then(|| size.value());
                sample.set_attributes(size.map(|size| font_attributes("", Some(size))).as_ref());
            } else {
                sample.set_attributes(Some(&font_attributes(&family, Some(size.value()))));
            }
        }
    };
    let update_sample = crate::dialogs::dialog_defaults::while_open(&dialog, update_sample);
    list.connect_row_selected({
        let update_sample = update_sample.clone();
        move |_, _| update_sample()
    });
    size.connect_value_changed({
        let update_sample = update_sample.clone();
        let size_chosen = size_chosen.clone();
        move |_| {
            size_chosen.set(true);
            update_sample();
        }
    });

    let apply_filter = {
        let list = list.clone();
        let choices = choices.clone();
        let search = search.clone();
        let filter_index = filter_index.clone();
        crate::dialogs::dialog_defaults::while_open(&dialog, move || {
            list.invalidate_filter();
            // Keep the selection on a visible row.
            let visible =
                |row: &gtk::ListBoxRow| row_visible(&choices, row, &search, filter_index.get());
            if list.selected_row().is_none_or(|row| !visible(&row)) {
                let first = (0..)
                    .map_while(|index| list.row_at_index(index))
                    .find(|row| visible(row));
                list.select_row(first.as_ref());
            }
        })
    };
    list.set_filter_func({
        let choices = choices.clone();
        let search = search.clone();
        let filter_index = filter_index.clone();
        move |row| row_visible(&choices, row, &search, filter_index.get())
    });
    for (index, button) in buttons.iter().enumerate() {
        let filter_index = filter_index.clone();
        let apply_filter = apply_filter.clone();
        button.connect_toggled(move |button| {
            if button.is_active() {
                filter_index.set(index);
                apply_filter();
            }
        });
    }
    search.connect_search_changed({
        let apply_filter = apply_filter.clone();
        move |_| apply_filter()
    });
    search.set_key_capture_widget(Some(&list));

    let move_selection = {
        // Weak: the filter of the list holds the search entry.
        let list = list.downgrade();
        let scroll = scroll.downgrade();
        move |forward: bool| {
            let (Some(list), Some(scroll)) = (list.upgrade(), scroll.upgrade()) else {
                return;
            };
            let current = list.selected_row().map_or(-1, |row| row.index());
            let mut index = current;
            loop {
                index += if forward { 1 } else { -1 };
                let Some(row) = (index >= 0).then(|| list.row_at_index(index)).flatten() else {
                    break;
                };
                if row.is_child_visible() {
                    list.select_row(Some(&row));
                    scroll_into_view(&scroll, &row);
                    break;
                }
            }
        }
    };
    search.connect_next_match({
        let move_selection = move_selection.clone();
        move |_| move_selection(true)
    });
    search.connect_previous_match(move |_| move_selection(false));

    let choose = {
        let weak = dialog.downgrade();
        let size = size.clone();
        let selected_family = selected_family.clone();
        crate::dialogs::dialog_defaults::while_open(&dialog, move || {
            let Some(family) = selected_family() else {
                return;
            };
            let chosen = size_chosen.get().then(|| size.value());
            let value = if family.is_empty() || family == fonts::SYSTEM_FAMILY {
                FontSpec::new(family, chosen)
            } else {
                FontSpec::new(family, Some(size.value()))
            };
            on_choose(value);
            if let Some(dialog) = weak.upgrade() {
                dialog.close();
            }
        })
    };
    search.connect_activate({
        let choose = choose.clone();
        move |_| choose()
    });
    list.connect_row_activated({
        let choose = choose.clone();
        move |_, _| choose()
    });
    size.connect_activate({
        let choose = choose.clone();
        move |_| choose()
    });

    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    cancel.connect_clicked({
        let dialog = dialog.downgrade();
        move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        }
    });
    let select = gtk::Button::with_label(&pgettext("button", "Select"));
    select.add_css_class("suggested-action");
    select.connect_clicked(move |_| choose());
    let header = adw::HeaderBar::new();
    header.set_show_start_title_buttons(false);
    header.set_show_end_title_buttons(false);
    header.pack_start(&cancel);
    header.pack_end(&select);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 8);
    body.set_margin_start(12);
    body.set_margin_end(12);
    body.set_margin_bottom(12);
    body.set_margin_top(6);
    body.append(&search);
    body.append(&filters);
    body.append(&scroll);
    body.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    body.append(&size_row);
    body.append(&sample);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&body));
    dialog.set_child(Some(&view));
    dialog.set_default_widget(Some(&select));
    dialog.set_focus(Some(&search));

    // Start on the current family (or System default).
    let start = current_spec
        .and_then(|spec| {
            choices
                .iter()
                .position(|choice| choice.family.eq_ignore_ascii_case(&spec.family))
        })
        .unwrap_or(0);
    let start_row = list.row_at_index(i32::try_from(start).unwrap_or(0));
    // The initial filter may hide the current family: fall back to All.
    if let Some(row) = &start_row
        && !row_visible(&choices, row, &search, filter_index.get())
        && let Some(all) = buttons.first()
    {
        all.set_active(true);
    }
    list.select_row(start_row.as_ref());
    update_sample();
    if let Some(row) = start_row {
        let scroll = scroll.clone();
        glib::idle_add_local_once(move || scroll_into_view(&scroll, &row));
    }
    dialog.present(Some(parent));
    dialog
}

fn row_visible(
    choices: &[Choice],
    row: &gtk::ListBoxRow,
    search: &gtk::SearchEntry,
    filter: usize,
) -> bool {
    let Some(choice) = usize::try_from(row.index())
        .ok()
        .and_then(|index| choices.get(index))
    else {
        return false;
    };
    let query = search.text().trim().to_lowercase();
    if !query.is_empty() {
        let in_category = FILTERS[filter]
            .1
            .is_none_or(|wanted| choice.category == Some(wanted));
        return in_category
            && choice.category.is_some()
            && choice.family.to_lowercase().contains(&query);
    }
    match (FILTERS[filter].1, choice.category) {
        // "From the skin" and "System default" belong to every filter.
        (None, _) | (Some(_), None) => true,
        (Some(wanted), Some(category)) => wanted == category,
    }
}

fn scroll_into_view(scroll: &gtk::ScrolledWindow, row: &gtk::ListBoxRow) {
    let adjustment = scroll.vadjustment();
    let Some(bounds) = row.compute_bounds(&row.parent().unwrap_or_else(|| row.clone().upcast()))
    else {
        return;
    };
    let top = f64::from(bounds.y());
    let bottom = top + f64::from(bounds.height());
    if top < adjustment.value() {
        adjustment.set_value(top);
    } else if bottom > adjustment.value() + adjustment.page_size() {
        adjustment.set_value(bottom - adjustment.page_size());
    }
}

/// Preferences row for the font of `target`, with Choose... and Reset buttons.
/// `save` persists a new font ("From the skin" has an empty family).
pub fn font_row(
    window: &impl IsA<gtk::Widget>,
    target: FontTarget,
    current: &FontSpec,
    save: impl Fn(&FontSpec) + Clone + 'static,
) -> adw::ActionRow {
    // The subtitle names a font: text, not markup.
    let row = adw::ActionRow::builder()
        .use_markup(false)
        .title(target.title())
        .build();
    let describe = move |spec: &FontSpec| {
        if spec.has_own_family() {
            return spec.label();
        }
        let font = if spec.is_system_default() {
            gettext("From the skin")
        } else if target.defaults_to_monospace() {
            gettext("System default (monospace)")
        } else {
            gettext("System default")
        };
        match spec.size {
            // Translators: {font} is "From the skin" or "System default", {size} the chosen font size in points.
            Some(size) => gettext("{font}, {size} pt").fill(&[
                ("font", &font),
                ("size", &((size * 10.0).round() / 10.0).to_string()),
            ]),
            None => font,
        }
    };
    row.set_subtitle(&describe(current));
    row.set_tooltip_text(Some(&target.tooltip()));
    let state = Rc::new(RefCell::new(current.clone()));
    let choose = gtk::Button::with_label(&gettext("Choose\u{2026}"));
    choose.set_valign(gtk::Align::Center);
    let reset = gtk::Button::from_icon_name("edit-undo-symbolic");
    reset.set_valign(gtk::Align::Center);
    reset.set_tooltip_text(Some(&gettext("Use the skin's font")));
    reset.add_css_class("flat");
    reset.set_sensitive(!current.is_unset());
    row.add_suffix(&choose);
    row.add_suffix(&reset);
    row.set_activatable_widget(Some(&choose));
    let update = {
        // Weak: the buttons that call this are in the row.
        let row = row.downgrade();
        let reset = reset.downgrade();
        let state = state.clone();
        move |value: &FontSpec| {
            if let (Some(row), Some(reset)) = (row.upgrade(), reset.upgrade()) {
                row.set_subtitle(&describe(value));
                reset.set_sensitive(!value.is_unset());
            }
            state.borrow_mut().clone_from(value);
        }
    };
    reset.connect_clicked({
        let save = save.clone();
        let update = update.clone();
        move |_| {
            let value = FontSpec::default();
            save(&value);
            update(&value);
        }
    });
    let window = window.clone().upcast::<gtk::Widget>();
    choose.connect_clicked(move |_| {
        let save = save.clone();
        let update = update.clone();
        let current = state.borrow().clone();
        present_picker(
            &window,
            &target.title(),
            &current,
            target.initial_filter(),
            move |value| {
                save(&value);
                update(&value);
            },
        );
    });
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn pump(duration: Duration) {
        let end = std::time::Instant::now() + duration;
        while std::time::Instant::now() < end {
            while glib::MainContext::default().iteration(false) {}
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn descendants(root: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
        let mut child = root.first_child();
        while let Some(widget) = child {
            out.push(widget.clone());
            descendants(&widget, out);
            child = widget.next_sibling();
        }
    }

    fn find<T: IsA<gtk::Widget>>(root: &gtk::Widget) -> Vec<T> {
        let mut all = Vec::new();
        descendants(root, &mut all);
        all.into_iter()
            .filter_map(|w| w.downcast::<T>().ok())
            .collect()
    }

    #[allow(clippy::redundant_closure_for_method_calls)]
    fn visible_families(list: &gtk::ListBox) -> Vec<String> {
        (0..)
            .map_while(|index| list.row_at_index(index))
            .filter(|row| row.is_child_visible())
            .filter_map(|row| row.child().and_downcast::<gtk::Label>())
            .map(|label| label.text().to_string())
            .collect()
    }

    /// Pango on Windows finds no other font for a chosen family by itself, so
    /// the viewer's text showed as boxes with the numbers of the characters.
    #[cfg(windows)]
    #[test]
    #[ignore = "requires a graphical display and a dedicated GTK thread"]
    fn a_chosen_font_has_no_boxes_for_other_scripts() {
        adw::init().unwrap();
        let label = gtk::Label::new(Some("中文 日本語 עברית العربية 한글"));
        label.add_css_class(VIEWER_CLASS);
        let window = gtk::Window::builder().child(&label).build();
        window.present();
        // A family of every Windows since Vista, and none of those scripts.
        for spec in [FontSpec::new("Consolas", None), FontSpec::default()] {
            apply(FontTarget::Viewer, &spec);
            pump(Duration::from_millis(300));
            assert_eq!(label.layout().unknown_glyphs_count(), 0, "{spec:?}");
        }
        window.close();
    }

    fn screenshot(name: &str) {
        pump(Duration::from_millis(500));
        if let Some(dir) = std::env::var_os("LCMD_FONT_SCREENSHOT_DIR") {
            let path = std::path::Path::new(&dir).join(name);
            assert!(
                std::process::Command::new("import")
                    .args(["-window", "root"])
                    .arg(path)
                    .status()
                    .expect("screenshot requires ImageMagick import")
                    .success()
            );
        }
    }

    #[test]
    #[ignore = "requires a graphical display and a dedicated GTK thread"]
    #[allow(clippy::too_many_lines, clippy::redundant_closure_for_method_calls)]
    fn picker_filters_searches_and_chooses_from_the_keyboard() {
        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return;
        }
        adw::init().unwrap();
        let window = adw::ApplicationWindow::new(
            &adw::Application::builder()
                .application_id("io.github.mrgryzon.lcmd.fontpickertest")
                .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
                .build(),
        );
        window.set_default_size(900, 800);
        window.present();
        pump(Duration::from_millis(300));
        let chosen = Rc::new(RefCell::new(None::<FontSpec>));
        let dialog = {
            let chosen = chosen.clone();
            present_picker(
                &window,
                "File list font",
                &FontSpec::default(),
                0,
                move |value| {
                    *chosen.borrow_mut() = Some(value);
                },
            )
        };
        pump(Duration::from_millis(500));
        let root = dialog.child().unwrap();
        let list = find::<gtk::ListBox>(&root).remove(0);
        let search = find::<gtk::SearchEntry>(&root).remove(0);
        let toggles = find::<gtk::ToggleButton>(&root);
        let toggle = |label: &str| {
            toggles
                .iter()
                .find(|button| button.label().as_deref() == Some(label))
                .cloned()
                .unwrap_or_else(|| panic!("filter {label}"))
        };

        let all = visible_families(&list);
        assert_eq!(all[..2], ["From the skin", "System default"], "{all:?}");
        for generic in ["Sans (generic)", "Serif (generic)", "Monospace (generic)"] {
            assert!(all.iter().any(|f| f == generic), "{all:?}");
        }
        screenshot("picker-all.png");

        toggle("Serif").set_active(true);
        pump(Duration::from_millis(300));
        let serif = visible_families(&list);
        assert!(serif.iter().any(|f| f == "DejaVu Serif"), "{serif:?}");
        assert!(!serif.iter().any(|f| f == "DejaVu Sans"), "{serif:?}");
        assert!(!serif.iter().any(|f| f.contains("Mono")), "{serif:?}");
        screenshot("picker-serif.png");

        toggle("Monospace").set_active(true);
        pump(Duration::from_millis(300));
        let mono = visible_families(&list);
        assert!(mono.iter().any(|f| f == "DejaVu Sans Mono"), "{mono:?}");
        assert!(!mono.iter().any(|f| f == "DejaVu Serif"), "{mono:?}");
        screenshot("picker-mono.png");

        toggle("Sans-serif").set_active(true);
        pump(Duration::from_millis(300));
        let sans = visible_families(&list);
        assert!(sans.iter().any(|f| f == "DejaVu Sans"), "{sans:?}");
        assert!(!sans.iter().any(|f| f == "DejaVu Sans Mono"), "{sans:?}");
        assert!(!sans.iter().any(|f| f == "DejaVu Serif"), "{sans:?}");
        screenshot("picker-sans.png");

        // The sample line follows the selected family and size.
        toggle("All").set_active(true);
        search.set_text("dejavu serif");
        pump(Duration::from_millis(300));
        let spin = find::<gtk::SpinButton>(&root).remove(0);
        spin.set_value(22.0);
        pump(Duration::from_millis(300));
        let sample = find::<gtk::Label>(&root)
            .into_iter()
            .find(|label| label.text().starts_with("The quick brown fox"))
            .expect("sample line");
        let attributes = sample.attributes().expect("sample has a font");
        let description = attributes
            .attributes()
            .into_iter()
            .find_map(|attribute| {
                attribute
                    .downcast_ref::<pango::AttrFontDesc>()
                    .map(pango::AttrFontDesc::desc)
            })
            .expect("font attribute");
        assert_eq!(description.family().as_deref(), Some("DejaVu Serif"));
        assert_eq!(description.size(), 22 * pango::SCALE);
        screenshot("picker-sample.png");

        // Type to search within All; Down moves; Enter chooses.
        toggle("All").set_active(true);
        search.set_text("dejavu s");
        pump(Duration::from_millis(300));
        let found = visible_families(&list);
        assert!(
            found.iter().all(|f| f.to_lowercase().contains("dejavu s")),
            "{found:?}"
        );
        let first_row = (0..)
            .map_while(|index| list.row_at_index(index))
            .find(|row| row.is_child_visible())
            .unwrap();
        list.select_row(Some(&first_row));
        let first = first_row.index();
        search.emit_by_name::<()>("next-match", &[]);
        assert_eq!(list.selected_row().unwrap().index(), first + 1);
        search.emit_by_name::<()>("previous-match", &[]);
        assert_eq!(list.selected_row().unwrap().index(), first);
        screenshot("picker-search.png");
        search.emit_by_name::<()>("activate", &[]);
        pump(Duration::from_millis(300));
        let value = chosen.borrow().clone().expect("Enter chooses");
        let spec = value;
        assert!(
            spec.family.to_lowercase().starts_with("dejavu s"),
            "{spec:?}"
        );
        assert!(spec.size.is_some());
        window.close();
    }
}
