//! The command palette (Ctrl+Shift+P): a popup near the top of the main window
//! with a filter entry and the list of every registered command.
//!
//! Commands come from [`lcmd_app::command_surfaces::registry`], the source of the
//! menus, toolbar and Shortcuts screen. Matching and ranking live in
//! [`lcmd_app::palette_match`]. Recently run commands are kept in the
//! `command_palette_recent` configuration key and listed first while the
//! filter is empty. Commands that cannot run right now are greyed out and
//! ignored on Enter or click. Focus stays in the entry; Up/Down/Page Up/Page
//! Down move the selection. Running a command (or Escape) closes the popup and
//! returns focus to the widget that had it, so the command acts on that panel.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::gdk::Key;
use gtk::prelude::*;
use lcmd_app::command_surfaces::{
    effective_accels, english_title, lookup, primary_accel, registry,
};
use lcmd_app::palette_match::{self, Hit, Item};
use lcmd_app::palette_terms;

use crate::i18n::gettext;
use crate::window::LcmdWindow;

const RECENT_KEY: &str = "command_palette_recent";
const PAGE: isize = 8;
const COMMAND_ID: &str = "app.command-palette";

struct PaletteCommand {
    item: Item,
    action: String,
    target: Option<String>,
    accel: Option<String>,
    available: bool,
    /// Why the operation policy refuses the command here (shown as a tooltip).
    denial: Option<String>,
    /// `Some(checked)` for stateful (check/radio) commands.
    checked: Option<bool>,
}

struct Palette {
    window: glib::WeakRef<LcmdWindow>,
    overlay: gtk::Overlay,
    scrim: gtk::Box,
    entry: gtk::Entry,
    list: gtk::ListBox,
    scroller: gtk::ScrolledWindow,
    commands: Vec<PaletteCommand>,
    items: Vec<Item>,
    /// `command_palette.similar_terms`, read when the palette opened.
    similar: bool,
    /// The window is narrow: rows leave out the category.
    narrow: bool,
    recent: RefCell<Vec<String>>,
    /// Command index of each list row.
    shown: RefCell<Vec<usize>>,
    /// Why each row matched when its title does not show it.
    hints: RefCell<Vec<Option<String>>>,
    previous_focus: RefCell<Option<glib::WeakRef<gtk::Widget>>>,
    done: Cell<bool>,
    refresh_pending: Cell<bool>,
}

thread_local! {
    /// The open palettes, at most one per window; also keeps them alive
    /// (signal handlers hold weak refs).
    static ACTIVE: RefCell<Vec<Rc<Palette>>> = const { RefCell::new(Vec::new()) };
}

fn action_of(id: &str) -> Option<(String, Option<String>)> {
    if let Some(command) = lookup(id) {
        return Some((command.action().to_owned(), command.target()));
    }
    let action = match id {
        "nav.places-left" => "places-left",
        "nav.places-right" => "places-right",
        "nav.places-active" => "places-active",
        "nav.bookmark-add" => "bookmark-add",
        "nav.cancel-loading" => "cancel-loading",
        "show.single-panel" => "single-panel",
        _ => return None,
    };
    Some((action.to_owned(), None))
}

/// Whether the command can do something right now (the window actions
/// themselves are always enabled, so this mirrors what they need).
fn available(window: &LcmdWindow, id: &str) -> bool {
    let state = window.state_snapshot();
    match id {
        "nav.cancel-loading" => matches!(
            state.panel(state.active).active_tab().load,
            lcmd_core::LoadState::Loading { .. }
        ),
        "file.copy"
        | "file.copy-here"
        | "file.copy-options"
        | "file.move-options"
        | "file.move"
        | "file.rename"
        | "file.multi-rename"
        | "file.delete"
        | "file.delete-permanent"
        | "clipboard.copy"
        | "clipboard.cut"
        | "file.view"
        | "file.edit"
        | "file.open-with"
        | "file.open-as-document"
        | "file.browse-inside"
        | "file.properties"
        | "file.pack"
        | "file.link"
        | "clipboard.copy-names"
        | "clipboard.copy-paths"
        | "file.test-archive"
        | "file.checksum-create" => !window.operation_entries(window.active()).is_empty(),
        "file.unpack" => crate::operations::unpack_available(window),
        "file.encode" | "file.decode" => window
            .operation_entries(window.active())
            .iter()
            .any(|entry| !entry.is_dir_like()),
        "file.split" => {
            let entries = window.operation_entries(window.active());
            entries.len() == 1 && !entries[0].is_dir_like()
        }
        "file.combine" => window
            .operation_entries(window.active())
            .iter()
            .any(|entry| {
                !entry.is_dir_like()
                    && lcmd_core::split::is_part_or_crc_name(&entry.name.to_string_lossy())
            }),
        "file.compare" => window.compare_pair().is_ok(),
        "file.checksum-verify" => window
            .operation_entries(window.active())
            .iter()
            .any(|entry| {
                !entry.is_dir()
                    && lcmd_core::checksum::is_checksum_file_name(&entry.name.to_string_lossy())
            }),
        "nav.back" => state.active_tab().history.can_go_back(),
        "nav.forward" => state.active_tab().history.can_go_forward(),
        "panel.close-tab" => {
            state.active_panel().tabs.len() > 1 && !state.active_tab().lock.is_locked()
        }
        "panel.move-tab-other-window" => crate::window::session_windows::open_windows().len() > 1,
        "panel.leave-results" => crate::panel::results_view::active_is_results(window),
        "drive.unmount" => crate::places::drives::command_available(window, false),
        "drive.eject" => crate::places::drives::command_available(window, true),
        "panel.reopen-tab" => !state.active_panel().closed_tabs.is_empty(),
        "nav.open-as-administrator" => crate::elevate::target(window, window.active()).is_some(),
        "nav.leave-administrator" => crate::elevate::can_leave(window, window.active()),
        _ => true,
    }
}

fn checked_state(window: &LcmdWindow, action: &str, target: Option<&str>) -> Option<bool> {
    let state = window.action_state(action)?;
    match (state.get::<bool>(), state.str(), target) {
        (Some(value), _, _) => Some(value),
        (None, Some(current), Some(target)) => Some(current == target),
        _ => None,
    }
}

fn load_commands(window: &LcmdWindow, similar: bool) -> Vec<PaletteCommand> {
    let effective = effective_accels(&window.config_snapshot().keymap.bindings);
    registry()
        .iter()
        .filter(|spec| spec.id != COMMAND_ID)
        .filter_map(|spec| {
            let (action, target) = action_of(&spec.id)?;
            if !window.has_action(&action) {
                return None;
            }
            let denial = window
                .action_denial(&action)
                .map(|denial| denial.reason)
                .or_else(|| crate::plugins::commands::denial(window, &spec.id));
            Some(PaletteCommand {
                item: item_for(&spec.id, &spec.title, &spec.category, similar),
                accel: primary_accel(&spec.id, &effective),
                available: denial.is_none() && available(window, &spec.id),
                denial,
                checked: checked_state(window, &action, target.as_deref()),
                action,
                target,
            })
        })
        .collect()
}

/// The palette item of a command; with similar terms it carries the search
/// terms and the English title, lowercased once here (not per keystroke).
fn item_for(id: &str, title: &str, category: &str, similar: bool) -> Item {
    let item = Item::new(id, title, category);
    if !similar {
        return item;
    }
    let english = english_title(id).unwrap_or(title);
    item.with_terms(palette_terms::terms_for(id, english), english)
}

fn load_recent(window: &LcmdWindow) -> Vec<String> {
    window
        .config_snapshot()
        .extra
        .get(RECENT_KEY)
        .and_then(toml::Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(|value| value.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn markup(text: &str, positions: &[usize]) -> String {
    let mut out = String::new();
    for (index, character) in text.chars().enumerate() {
        let escaped = glib::markup_escape_text(&character.to_string());
        if positions.contains(&index) {
            out.push_str("<b><u>");
            out.push_str(&escaped);
            out.push_str("</u></b>");
        } else {
            out.push_str(&escaped);
        }
    }
    out
}

/// Whether the palette of `window` is open.
pub(crate) fn is_open(window: &LcmdWindow) -> bool {
    ACTIVE.with(|active| {
        active
            .borrow()
            .iter()
            .any(|palette| palette.window.upgrade().as_ref() == Some(window))
    })
}

/// Open the palette on `window` (does nothing if it is already open).
pub fn open(window: &LcmdWindow) {
    if is_open(window) {
        return;
    }
    let overlay = window.palette_overlay();
    let similar = window.config_snapshot().command_palette.similar_terms;
    let commands = load_commands(window, similar);
    let items = commands
        .iter()
        .map(|command| command.item.clone())
        .collect();

    let entry = gtk::Entry::builder()
        .placeholder_text(gettext("Type a command"))
        .hexpand(true)
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(8)
        .margin_end(8)
        .build();
    entry.update_property(&[gtk::accessible::Property::Label(&gettext(
        "Command palette filter",
    ))]);
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Browse)
        .focusable(false)
        .activate_on_single_click(true)
        .build();
    list.add_css_class("navigation-sidebar");
    list.set_placeholder(Some(
        &gtk::Label::builder()
            .label(gettext("No matching commands"))
            .css_classes(["dim-label"])
            .margin_top(12)
            .margin_bottom(12)
            .build(),
    ));
    let scroller = gtk::ScrolledWindow::builder()
        .child(&list)
        .hscrollbar_policy(gtk::PolicyType::Never)
        // A fixed height: resizing the popup while the user types would make
        // it jump (and some X servers refuse to resize popups).
        .min_content_height((window.height() / 2).clamp(120, 400))
        .max_content_height((window.height() / 2).clamp(120, 400))
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&entry);
    content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    content.append(&scroller);
    // Never wider than a narrow window.
    let width = (window.width() - 24).min(640);
    content.set_size_request(width, -1);

    content.add_css_class("command-palette");
    content.add_css_class("background");
    content.set_halign(gtk::Align::Center);
    content.set_valign(gtk::Align::Start);
    content.set_margin_top(48);
    // The scrim covers the window so clicks outside the card close the
    // palette instead of reaching the panels (the palette is modal).
    let scrim = gtk::Box::new(gtk::Orientation::Vertical, 0);
    scrim.append(&content);
    overlay.add_overlay(&scrim);

    let palette = Rc::new(Palette {
        window: window.downgrade(),
        overlay,
        scrim,
        entry,
        list,
        scroller,
        commands,
        items,
        similar,
        narrow: width < NARROW_WIDTH,
        recent: RefCell::new(load_recent(window)),
        shown: RefCell::new(Vec::new()),
        hints: RefCell::new(Vec::new()),
        previous_focus: RefCell::new(
            gtk::prelude::GtkWindowExt::focus(window).map(|widget| widget.downgrade()),
        ),
        done: Cell::new(false),
        refresh_pending: Cell::new(false),
    });
    connect(&palette);
    palette.refresh();
    ACTIVE.with(|active| active.borrow_mut().push(palette.clone()));
    palette.entry.grab_focus();
}

fn connect(palette: &Rc<Palette>) {
    let weak = Rc::downgrade(palette);
    palette.entry.connect_changed({
        let weak = weak.clone();
        move |_| {
            if let Some(palette) = weak.upgrade() {
                palette.schedule_refresh();
            }
        }
    });
    palette.entry.connect_activate({
        let weak = weak.clone();
        move |_| {
            if let Some(palette) = weak.upgrade() {
                palette.run_selected();
            }
        }
    });
    palette.list.connect_row_activated({
        let weak = weak.clone();
        move |_, row| {
            if let Some(palette) = weak.upgrade() {
                palette.run_row(usize::try_from(row.index()).ok());
            }
        }
    });
    let outside = gtk::GestureClick::new();
    outside.connect_pressed({
        let weak = weak.clone();
        move |gesture, _, x, y| {
            let Some(palette) = weak.upgrade() else {
                return;
            };
            let on_scrim = palette
                .scrim
                .pick(x, y, gtk::PickFlags::DEFAULT)
                .is_none_or(|widget| widget == *palette.scrim.upcast_ref::<gtk::Widget>());
            if on_scrim {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                palette.finish(None, true);
            }
        }
    });
    palette.scrim.add_controller(outside);
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let Some(palette) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let ctrl = modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK);
        match key {
            Key::Escape => palette.finish(None, true),
            Key::Down | Key::KP_Down => palette.move_by(1),
            Key::Up | Key::KP_Up => palette.move_by(-1),
            Key::Page_Down | Key::KP_Page_Down => palette.move_by(PAGE),
            Key::Page_Up | Key::KP_Page_Up => palette.move_by(-PAGE),
            Key::Home | Key::KP_Home if ctrl => palette.move_by(isize::MIN / 2),
            Key::End | Key::KP_End if ctrl => palette.move_by(isize::MAX / 2),
            // Tab must not move focus out of the entry.
            Key::Tab | Key::ISO_Left_Tab => {}
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    });
    palette.entry.add_controller(keys);
}

impl Palette {
    /// Rebuild the list once the current key event is fully handled.
    fn schedule_refresh(self: &Rc<Self>) {
        if self.refresh_pending.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(palette) = weak.upgrade() {
                palette.refresh();
            }
        });
    }

    fn refresh(&self) {
        self.refresh_pending.set(false);
        let hits = palette_match::rank_with(
            &self.entry.text(),
            &self.items,
            &self.recent.borrow(),
            self.similar,
        );
        while let Some(row) = self.list.row_at_index(0) {
            self.list.remove(&row);
        }
        let mut shown = self.shown.borrow_mut();
        shown.clear();
        let mut why = self.hints.borrow_mut();
        why.clear();
        let mut first_enabled = None;
        for hit in &hits {
            let command = &self.commands[hit.index];
            if command.available && first_enabled.is_none() {
                first_enabled = Some(shown.len());
            }
            shown.push(hit.index);
            why.push(hit.hint.clone());
            self.list.append(&row_for(command, hit, self.narrow));
        }
        drop(shown);
        drop(why);
        if hits.is_empty() {
            // The empty state is only drawn; say it, as the focus stays in
            // the entry while the results change.
            self.announce(&gettext("No matching commands"));
        }
        self.select(first_enabled.or((!hits.is_empty()).then_some(0)));
    }

    fn select(&self, index: Option<usize>) {
        let Some(row) = index.and_then(|index| self.list.row_at_index(i32::try_from(index).ok()?))
        else {
            return;
        };
        self.list.select_row(Some(&row));
        if let Some(command) = self
            .shown
            .borrow()
            .get(usize::try_from(row.index()).unwrap_or(usize::MAX))
            .and_then(|&index| self.commands.get(index))
        {
            // The focus stays in the entry, so the highlighted result is
            // announced for the screen reader.
            self.announce(&command.item.label);
        }
        let adjustment = self.scroller.vadjustment();
        if let Some(bounds) = row.compute_bounds(&self.list) {
            let (top, bottom) = (
                f64::from(bounds.y()),
                f64::from(bounds.y() + bounds.height()),
            );
            if top < adjustment.value() {
                adjustment.set_value(top);
            } else if bottom > adjustment.value() + adjustment.page_size() {
                adjustment.set_value(bottom - adjustment.page_size());
            }
        }
    }

    fn announce(&self, text: &str) {
        crate::a11y::announce(&self.entry, text);
    }

    fn selected(&self) -> Option<usize> {
        usize::try_from(self.list.selected_row()?.index()).ok()
    }

    fn move_by(&self, delta: isize) {
        let len = self.shown.borrow().len();
        let current = self.selected().unwrap_or(0);
        self.select(Some(palette_match::move_selection(current, len, delta)));
    }

    fn run_selected(&self) {
        if self.refresh_pending.get() {
            self.refresh();
        }
        self.run_row(self.selected());
    }

    fn run_row(&self, row: Option<usize>) {
        let Some(command) = row
            .and_then(|row| self.shown.borrow().get(row).copied())
            .map(|index| &self.commands[index])
        else {
            return;
        };
        if command.available {
            self.finish(row, true);
        }
    }

    /// Close the popup; with `row`, run that command afterwards. With
    /// `restore_focus` the previously focused widget gets focus back.
    fn finish(&self, row: Option<usize>, restore_focus: bool) {
        if self.done.replace(true) {
            return;
        }
        let window = self.window.upgrade();
        if restore_focus
            && let Some(widget) = self
                .previous_focus
                .borrow()
                .as_ref()
                .and_then(glib::WeakRef::upgrade)
        {
            widget.grab_focus();
        }
        let command = row
            .and_then(|row| self.shown.borrow().get(row).copied())
            .map(|index| &self.commands[index]);
        if let (Some(window), Some(command)) = (window.as_ref(), command) {
            let mut recent = self.recent.borrow().clone();
            palette_match::push_recent(&mut recent, &command.item.id);
            // Persisting is best effort; the list still works in memory.
            let _ = window.save_config_setting(RECENT_KEY, &recent);
            let action = command.action.clone();
            let target = command.target.clone();
            let weak = window.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(window) = weak.upgrade() {
                    let parameter = target.as_ref().map(ToVariant::to_variant);
                    gio::prelude::ActionGroupExt::activate_action(
                        &window,
                        &action,
                        parameter.as_ref(),
                    );
                }
            });
        }
        self.overlay.remove_overlay(&self.scrim);
        ACTIVE.with(|active| {
            active
                .borrow_mut()
                .retain(|palette| !std::ptr::eq(Rc::as_ptr(palette), self));
        });
    }
}

/// Below this width the rows show only the title and the shortcut.
const NARROW_WIDTH: i32 = 480;

fn row_for(command: &PaletteCommand, hit: &Hit, narrow: bool) -> gtk::ListBoxRow {
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    line.set_margin_start(6);
    line.set_margin_end(6);
    line.set_margin_top(5);
    line.set_margin_bottom(5);
    let mark = gtk::Image::new();
    if command.checked == Some(true) {
        mark.set_icon_name(Some("object-select-symbolic"));
    } else if hit.recent && command.checked.is_none() {
        mark.set_icon_name(Some("document-open-recent-symbolic"));
    } else {
        mark.set_icon_name(Some("object-select-symbolic"));
        mark.set_opacity(0.0);
    }
    line.append(&mark);
    let label = gtk::Label::builder()
        .use_markup(true)
        .label(markup(&command.item.label, &hit.label_positions))
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    line.append(&label);
    if let Some(hint) = hit.hint.as_ref().filter(|_| !narrow) {
        // Why the command matched when its title does not show it.
        line.append(
            &gtk::Label::builder()
                .label(hint)
                .css_classes(["dim-label", "caption"])
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .max_width_chars(24)
                .build(),
        );
    }
    let category = gtk::Label::builder()
        .use_markup(true)
        .label(markup(&command.item.category, &hit.category_positions))
        .css_classes(["dim-label", "caption"])
        .build();
    if !narrow {
        line.append(&category);
    }
    let accel = command.accel.as_deref().map_or_else(
        || gtk::Label::new(None).upcast::<gtk::Widget>(),
        // GtkShortcutLabel is deprecated since GTK 4.18 (no replacement before
        // libadwaita 1.8).
        #[allow(deprecated)]
        |accel| gtk::ShortcutLabel::new(accel).upcast(),
    );
    if !narrow {
        accel.set_size_request(120, -1);
    }
    accel.set_halign(gtk::Align::End);
    line.append(&accel);
    let row = gtk::ListBoxRow::builder()
        .child(&line)
        .focusable(false)
        .build();
    if !command.available {
        row.add_css_class("palette-disabled");
    }
    if let Some(reason) = &command.denial {
        row.set_tooltip_text(Some(reason));
    }
    if command.checked.is_some() {
        row.update_state(&[gtk::accessible::State::Checked(
            if command.checked == Some(true) {
                gtk::AccessibleTristate::True
            } else {
                gtk::AccessibleTristate::False
            },
        )]);
    }
    row.update_property(&[gtk::accessible::Property::Label(&command.item.label)]);
    if let Some(hint) = &hit.hint {
        row.update_property(&[gtk::accessible::Property::Description(hint)]);
    }
    row
}

/// Tests: whether the palette would offer the command `id` as available now.
#[cfg(test)]
pub(crate) fn available_for_test(window: &LcmdWindow, id: &str) -> bool {
    available(window, id)
}

/// What the GUI tests can observe of the open palette.
#[cfg(test)]
pub(crate) struct View {
    pub visible: bool,
    pub text: String,
    /// `(command id, available, checked)` of each row, top to bottom.
    pub rows: Vec<(String, bool, Option<bool>)>,
    /// The hint of each row (the matched search term or English title).
    pub hints: Vec<Option<String>>,
    pub selected: Option<usize>,
    pub entry_has_focus: bool,
}

#[cfg(test)]
pub(crate) fn view() -> Option<View> {
    ACTIVE.with(|active| {
        let palette = active.borrow();
        let palette = palette.last()?;
        Some(View {
            visible: palette.scrim.is_mapped(),
            text: palette.entry.text().to_string(),
            rows: palette
                .shown
                .borrow()
                .iter()
                .map(|&index| {
                    let command = &palette.commands[index];
                    (command.item.id.clone(), command.available, command.checked)
                })
                .collect(),
            hints: palette.hints.borrow().clone(),
            selected: palette.selected(),
            entry_has_focus: palette.window.upgrade().is_some_and(|window| {
                gtk::prelude::GtkWindowExt::focus(&window).is_some_and(|focus| {
                    focus.is_ancestor(&palette.entry)
                        || focus == *palette.entry.upcast_ref::<gtk::Widget>()
                })
            }),
        })
    })
}
