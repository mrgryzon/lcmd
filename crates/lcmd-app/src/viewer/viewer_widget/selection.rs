//! The selection of the viewer: two positions in the document
//! (`lcmd_core::viewer::selection`), whatever part of it is loaded. It is drawn
//! over the content from the labels in view, each of which names its place in
//! the document, and copied by reading the file or the document, never the
//! widgets.

use std::io;
use std::rc::Rc;
use std::sync::Arc;

use gtk::prelude::*;
use lcmd_core::CancelToken;
use lcmd_core::viewer::selection::{Selection, floor_boundary};
use lcmd_core::viewer::{COPY_LIMIT, HEX_COPY_LIMIT, ViewerFile};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::controls::{focus_content, root_focus};
use super::formatted::mode_file;
use super::modes::{format_hex, shown_name};
use super::plugin::{DOCUMENT_PAGE, TABLE_PAGE};
use super::select_input::PRIMARY_LIMIT;
use super::{Inner, ViewerMode};
use crate::i18n::{Fill, gettext, pgettext};

/// Set on the drawing while something is selected.
const HAS_SELECTION: &str = "has-selection";

/// How strong the colour over selected text is.
const TINT: f32 = 0.3;

/// The widget name of a label that shows the text of `unit` from byte `base`.
pub(crate) fn place(unit: u64, base: usize) -> String {
    format!("sel:{unit}:{base}")
}

fn place_of(widget: &gtk::Widget) -> Option<(u64, usize)> {
    let name = widget.widget_name();
    let (unit, base) = name.strip_prefix("sel:")?.split_once(':')?;
    Some((unit.parse().ok()?, base.parse().ok()?))
}

/// The selection, when it holds something.
pub(super) fn selected(inner: &Inner) -> Option<Selection> {
    inner.selection.get().filter(|found| !found.is_empty())
}

pub(super) fn set(inner: &Inner, selection: Option<Selection>) {
    inner.selection.set(selection);
    if selected(inner).is_some() {
        inner.selection_area.add_css_class(HAS_SELECTION);
    } else {
        inner.selection_area.remove_css_class(HAS_SELECTION);
    }
    redraw(inner);
}

/// Removes the selection and forgets the last click.
pub(super) fn clear(inner: &Inner) {
    if inner.selection.get().is_some() {
        set(inner, None);
    }
}

pub(super) fn redraw(inner: &Inner) {
    // The labels of the metadata are built without their places.
    if inner.stack.visible_child_name().as_deref() == Some("metadata") {
        metadata_units(inner);
    }
    inner.selection_area.queue_draw();
}

/// Stops a copy still being made (the file or the view changes).
pub(super) fn cancel(inner: &Inner) {
    inner.copy_cancel.borrow().cancel();
}

/// Whether the page shown has text to select.
pub(super) fn has_text(inner: &Inner) -> bool {
    match inner.stack.visible_child_name().as_deref() {
        Some("text") => mode_file(inner).is_some(),
        Some("hex") => inner.file.borrow().is_some(),
        Some("document") => inner.document.is_loaded(),
        Some(DOCUMENT_PAGE) => inner.plugins.document.is_loaded(),
        Some(TABLE_PAGE) => super::plugin::table_rows(inner).is_some(),
        Some("metadata") => true,
        _ => false,
    }
}

/// Selects the whole document; false when the page shown has no text.
pub(super) fn select_all(inner: &Inner) -> bool {
    if !has_text(inner) {
        return false;
    }
    set(inner, Some(Selection::ALL));
    true
}

/// The widgets of the page shown, in the order of the tree.
fn walk(widget: &gtk::Widget, found: &mut impl FnMut(&gtk::Widget) -> bool) {
    if !found(widget) {
        return;
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        child = current.next_sibling();
        walk(&current, found);
    }
}

/// The labels in view that show text of the document, with their places.
pub(super) fn labels(inner: &Inner) -> Vec<(u64, usize, gtk::Label)> {
    let mut labels = Vec::new();
    let Some(page) = inner.stack.visible_child() else {
        return labels;
    };
    walk(&page, &mut |widget| {
        if !widget.is_mapped() {
            return false;
        }
        if let Some(label) = widget.downcast_ref::<gtk::Label>()
            && let Some((unit, base)) = place_of(widget)
        {
            labels.push((unit, base, label.clone()));
        }
        true
    });
    labels
}

/// The titles and values of the metadata, a row each; their labels get their
/// places.
fn metadata_units(inner: &Inner) -> Vec<String> {
    let mut units: Vec<String> = Vec::new();
    walk(inner.metadata.widget().upcast_ref(), &mut |widget| {
        let unit = units.len() as u64;
        if let Some(group) = widget.downcast_ref::<adw::PreferencesGroup>() {
            let title = group.title();
            if !title.is_empty() {
                if !units.is_empty() {
                    units.push(String::new());
                }
                tag(widget, &title, units.len() as u64, 0);
                units.push(title.into());
            }
        }
        if let Some(row) = widget.downcast_ref::<adw::ActionRow>() {
            let title = row.title();
            let value = row.subtitle().unwrap_or_default();
            tag(widget, &title, unit, 0);
            tag(widget, &value, unit, title.len() + 1);
            units.push(format!("{title}\t{value}"));
            return false;
        }
        true
    });
    units
}

/// Names the label within `widget` that shows `text`.
fn tag(widget: &gtk::Widget, text: &str, unit: u64, base: usize) {
    let mut done = false;
    walk(widget, &mut |child| {
        if !done
            && let Some(label) = child.downcast_ref::<gtk::Label>()
            && label.text() == text
            && (place_of(child).is_none() || child.widget_name() == place(unit, base))
        {
            child.set_widget_name(&place(unit, base));
            done = true;
        }
        !done
    });
}

/// The rows of the hex view: the offset of each and its text.
pub(super) fn hex_rows(inner: &Inner) -> Vec<(u64, String)> {
    let buffer = inner.hex_view.buffer();
    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
    let top = inner.hex_top.get();
    (top..)
        .step_by(16)
        .zip(text.lines().map(str::to_owned))
        .collect()
}

/// Draws the colour of the selection over what of it is in view.
fn draw(inner: &Inner, area: &gtk::DrawingArea, context: &gtk::cairo::Context) {
    let Some(selection) = selected(inner) else {
        return;
    };
    let Some(page) = inner.stack.visible_child() else {
        return;
    };
    let color = area.color();
    context.set_source_rgba(
        f64::from(color.red()),
        f64::from(color.green()),
        f64::from(color.blue()),
        f64::from(color.alpha() * TINT),
    );
    if let Some(bounds) = page.compute_bounds(area) {
        context.rectangle(
            f64::from(bounds.x()),
            f64::from(bounds.y()),
            f64::from(bounds.width()),
            f64::from(bounds.height()),
        );
        context.clip();
    }
    if inner.stack.visible_child_name().as_deref() == Some("hex") {
        draw_hex(inner, area, context, selection);
    } else {
        for (unit, base, label) in labels(inner) {
            draw_label(area, context, selection, unit, base, &label);
        }
    }
    // Nothing to report: a failure leaves the selection unpainted.
    let _ = context.fill();
}

fn draw_hex(
    inner: &Inner,
    area: &gtk::DrawingArea,
    context: &gtk::cairo::Context,
    selection: Selection,
) {
    let view = &inner.hex_view;
    let buffer = view.buffer();
    for (line, (offset, text)) in (0..).zip(hex_rows(inner)) {
        let Some((from, to)) = selection.piece(offset, 0, text.len()) else {
            continue;
        };
        let place = |column: usize| {
            let iter = buffer.iter_at_line_offset(line, i32::try_from(column).unwrap_or(0))?;
            let found = view.iter_location(&iter);
            let (x, y) =
                view.buffer_to_window_coords(gtk::TextWindowType::Widget, found.x(), found.y());
            #[allow(clippy::cast_precision_loss)] // Pixels.
            let point = gtk::graphene::Point::new(x as f32, y as f32);
            Some((view.compute_point(area, &point)?, found.height()))
        };
        if let (Some((start, height)), Some((end, _))) = (place(from), place(to)) {
            context.rectangle(
                f64::from(start.x()),
                f64::from(start.y()),
                f64::from(end.x() - start.x()),
                f64::from(height),
            );
        }
    }
}

fn draw_label(
    area: &gtk::DrawingArea,
    context: &gtk::cairo::Context,
    selection: Selection,
    unit: u64,
    base: usize,
    label: &gtk::Label,
) {
    let text = label.text();
    let Some((from, to)) = selection.piece(unit, base, text.len()) else {
        return;
    };
    let Some(origin) = label.compute_point(area, &gtk::graphene::Point::new(0.0, 0.0)) else {
        return;
    };
    let layout = label.layout();
    let (offset_x, offset_y) = label.layout_offsets();
    let left = f64::from(origin.x()) + f64::from(offset_x);
    let top = f64::from(origin.y()) + f64::from(offset_y);
    let scale = f64::from(gtk::pango::SCALE);
    let from = i32::try_from(floor_boundary(&text, from)).unwrap_or(i32::MAX);
    let to = i32::try_from(floor_boundary(&text, to)).unwrap_or(i32::MAX);
    // The selection goes on past the end of this text: its line break shows.
    let goes_on = selection.range().1.unit > unit;
    let mut lines = layout.iter();
    loop {
        let Some(line) = lines.line_readonly() else {
            break;
        };
        let (_, logical) = lines.line_extents();
        let start = line.start_index();
        let end = start + line.length();
        let last = lines.at_last_line();
        if to >= start && from <= end {
            let a = f64::from(line.index_to_x(from.clamp(start, end), false));
            let b = f64::from(line.index_to_x(to.clamp(start, end), false));
            let mut width = (b - a).abs() / scale;
            if goes_on && last {
                width += f64::from(logical.height()) / scale / 3.0;
            }
            context.rectangle(
                left + (f64::from(logical.x()) + a.min(b)) / scale,
                top + f64::from(logical.y()) / scale,
                width,
                f64::from(logical.height()) / scale,
            );
        }
        if !lines.next_line() {
            break;
        }
    }
}

/// What a worker reads from the file.
#[derive(Clone, Copy)]
enum Form {
    Text,
    Hex,
}

/// The rows of the hex dump of the selection.
fn hex_text(
    file: &ViewerFile,
    selection: Selection,
    limit: u64,
    cancel: &CancelToken,
) -> io::Result<Option<String>> {
    let (start, end) = selection.range();
    let first = start.unit.min(file.len());
    let stop = end.unit.saturating_add(16).min(file.len());
    if stop.saturating_sub(first) > limit {
        return Ok(None);
    }
    let mut text = String::new();
    let mut offset = first;
    while offset < stop {
        // Whole rows, within what one read gives.
        let length = (stop - offset).min(64 * 1024);
        let bytes = file.read_bytes(offset, usize::try_from(length).unwrap_or(0), cancel)?;
        if bytes.is_empty() {
            break;
        }
        for (row, line) in (offset..)
            .step_by(16)
            .zip(format_hex(offset, &bytes).lines())
        {
            text.push_str(selection.cut(row, line));
            if row < end.unit {
                text.push('\n');
            }
        }
        offset += bytes.len() as u64;
    }
    Ok(Some(text))
}

/// Where a copy goes: the clipboard, or quietly the primary selection (middle
/// click paste).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Clipboard,
    Primary,
}

/// Puts `text` on the clipboard and, when all was selected but the view does
/// not hold all of the file, says so.
fn put(inner: &Inner, target: Target, selection: Selection, text: &str) {
    if text.is_empty() {
        return;
    }
    if target == Target::Primary {
        inner.stack.primary_clipboard().set_text(text);
        return;
    }
    inner.stack.clipboard().set_text(text);
    if selection == Selection::ALL
        && let Some(status) = partial_status(inner)
    {
        say(inner, &status);
    }
}

fn say(inner: &Inner, message: &str) {
    inner.status.set_text(message);
    crate::a11y::announce(&inner.status, message);
}

/// The status line that says which part is shown, when it is not all.
fn partial_status(inner: &Inner) -> Option<String> {
    match inner.mode.get() {
        ViewerMode::Formatted => inner
            .formatted
            .borrow()
            .as_ref()
            .filter(|formatted| formatted.report.input_truncated)
            .map(|formatted| formatted.file.progress().line_count)
            .and_then(|lines| super::formatted::status_text(inner, lines)),
        ViewerMode::Text | ViewerMode::Hex => {
            let name = shown_name(inner);
            (name != inner.shown).then_some(name)
        }
        ViewerMode::Preview if super::preview::shows_document(inner) => {
            let cuts = inner.document.cuts();
            (!cuts.is_empty()).then(|| crate::viewer::document_view::cut_notes(&cuts).join(" "))
        }
        ViewerMode::Preview | ViewerMode::Metadata | ViewerMode::Plugin(_) => None,
    }
}

/// Copies what is selected.
pub(super) fn copy(inner: &Rc<Inner>) {
    cancel(inner);
    copy_to(inner, Target::Clipboard);
}

/// Makes a selection made with the mouse or keys the primary selection, as
/// GTK's own would be, unless it is large.
pub(super) fn publish_primary(inner: &Rc<Inner>) {
    copy_to(inner, Target::Primary);
}

fn copy_to(inner: &Rc<Inner>, target: Target) {
    let Some(selection) = selected(inner) else {
        return;
    };
    let (file, form): (Option<Arc<ViewerFile>>, Form) =
        match inner.stack.visible_child_name().as_deref() {
            Some("text") => (mode_file(inner), Form::Text),
            Some("hex") => (inner.file.borrow().clone(), Form::Hex),
            Some("document") => {
                return put(
                    inner,
                    target,
                    selection,
                    &inner.document.text_between(selection),
                );
            }
            Some(DOCUMENT_PAGE) => {
                let text = inner.plugins.document.text_between(selection);
                return put(inner, target, selection, &text);
            }
            Some(TABLE_PAGE) => {
                if let Some((head, rows)) = super::plugin::table_rows(inner) {
                    let mut text = selection.of_units(&rows);
                    // The headings belong to the whole table.
                    if selection == Selection::ALL
                        && let Some(head) = head
                    {
                        text.insert_str(0, &format!("{head}\n"));
                    }
                    put(inner, target, selection, &text);
                }
                return;
            }
            Some("metadata") => {
                return put(
                    inner,
                    target,
                    selection,
                    &selection.of_units(&metadata_units(inner)),
                );
            }
            _ => return,
        };
    let Some(file) = file else { return };
    let token = CancelToken::default();
    // Only the newest copy of a kind matters; a primary one stops no other.
    if target == Target::Clipboard {
        inner.copy_cancel.replace(token.clone());
    }
    let (text_limit, hex_limit) = match target {
        Target::Clipboard => (COPY_LIMIT, HEX_COPY_LIMIT),
        Target::Primary => (PRIMARY_LIMIT, PRIMARY_LIMIT),
    };
    let worker = token.clone();
    let work = gio::spawn_blocking(move || match form {
        Form::Text => file.text_between(selection, text_limit, &worker),
        Form::Hex => hex_text(&file, selection, hex_limit, &worker),
    });
    let inner = Rc::downgrade(inner);
    glib::spawn_future_local(async move {
        let result = work.await;
        let Some(inner) = inner.upgrade() else { return };
        if token.is_cancelled() {
            return;
        }
        match result {
            // Not replaced by a later selection meanwhile.
            Ok(Ok(Some(text)))
                if target == Target::Clipboard || inner.selection.get() == Some(selection) =>
            {
                put(&inner, target, selection, &text);
            }
            _ if target == Target::Primary => {}
            Ok(Ok(Some(text))) => put(&inner, target, selection, &text),
            Ok(Ok(None)) => {
                let limit = match form {
                    Form::Text => COPY_LIMIT,
                    Form::Hex => HEX_COPY_LIMIT,
                };
                // Translators: viewer status after Ctrl+C; {path} is the viewed
                // file and {size} the most that is copied, such as "64 MiB".
                let message = gettext("{path} — nothing copied: more than {size} is selected")
                    .fill(&[
                        ("path", &shown_name(&inner)),
                        ("size", &crate::appearance::size_format::format(limit)),
                    ]);
                say(&inner, &message);
            }
            Ok(Err(error)) => {
                // Translators: {error} is the reason the bytes could not be read.
                say(
                    &inner,
                    &gettext("Cannot read bytes: {error}").fill(&[("error", &error)]),
                );
            }
            Err(_) => {}
        }
    });
}

/// Whether the keys belong to a text field or an open popover.
fn keys_are_taken(inner: &Inner) -> bool {
    root_focus(&inner.stack).is_some_and(|focus| {
        focus.is::<gtk::Editable>() || focus.ancestor(gtk::Popover::static_type()).is_some()
    })
}

/// The context menu of the text.
pub(super) struct Menu {
    /// The parent of the popover.
    root: glib::WeakRef<gtk::Box>,
    popover: gtk::PopoverMenu,
    copy: gio::SimpleAction,
}

impl Menu {
    fn popup(&self, inner: &Inner, x: f64, y: f64) {
        self.copy.set_enabled(selected(inner).is_some());
        #[allow(clippy::cast_possible_truncation)]
        let at = gtk::graphene::Point::new(x as f32, y as f32);
        let Some(at) = self
            .root
            .upgrade()
            .and_then(|root| inner.stack.compute_point(&root, &at))
        else {
            return;
        };
        #[allow(clippy::cast_possible_truncation)]
        self.popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(
            at.x() as i32,
            at.y() as i32,
            1,
            1,
        )));
        self.popover.popup();
        // The arrows, Enter and Escape act on the menu at once.
        self.popover.child_focus(gtk::DirectionType::TabForward);
    }

    /// Closes the menu when it is open (Escape).
    pub(super) fn dismiss(&self) -> bool {
        let open = self.popover.is_visible();
        if open {
            self.popover.popdown();
        }
        open
    }
}

/// Opens the context menu at a point of the content; false when the page has
/// no text.
pub(super) fn popup_at(inner: &Inner, x: f64, y: f64) -> bool {
    let menu = inner.text_menu.borrow().clone();
    let Some(menu) = menu.filter(|_| has_text(inner)) else {
        return false;
    };
    menu.popup(inner, x, y);
    true
}

/// Opens the context menu from the keyboard; false when the page has no text.
pub(super) fn popup_menu(inner: &Inner) -> bool {
    if !has_text(inner) {
        return false;
    }
    let menu = inner.text_menu.borrow().clone();
    if let Some(menu) = menu {
        let (width, height) = (inner.stack.width(), inner.stack.height());
        menu.popup(inner, f64::from(width / 2), f64::from(height / 2));
    }
    true
}

fn connect_menu(root: &gtk::Box, inner: &Rc<Inner>) {
    let copy_action = gio::SimpleAction::new("copy", None);
    {
        let weak = Rc::downgrade(inner);
        copy_action.connect_activate(move |_, _| {
            if let Some(inner) = weak.upgrade() {
                copy(&inner);
            }
        });
    }
    let select_action = gio::SimpleAction::new("select-all", None);
    {
        let weak = Rc::downgrade(inner);
        select_action.connect_activate(move |_, _| {
            if let Some(inner) = weak.upgrade() {
                select_all(&inner);
            }
        });
    }
    let actions = gio::SimpleActionGroup::new();
    actions.add_action(&copy_action);
    actions.add_action(&select_action);
    root.insert_action_group("viewer-text", Some(&actions));
    let model = gio::Menu::new();
    for (label, action, accel) in [
        (
            pgettext("context menu", "Copy"),
            "viewer-text.copy",
            "<Control>c",
        ),
        (
            gettext("Select all"),
            "viewer-text.select-all",
            "<Control>a",
        ),
    ] {
        let item = gio::MenuItem::new(Some(&label), Some(action));
        item.set_attribute_value("accel", Some(&accel.to_variant()));
        model.append_item(&item);
    }
    let popover = gtk::PopoverMenu::from_model(Some(&model));
    popover.set_has_arrow(false);
    popover.set_halign(gtk::Align::Start);
    // Not the stack: it takes every child for a page when it is disposed.
    popover.set_parent(root);
    root.connect_destroy({
        let popover = popover.clone();
        move |_| popover.unparent()
    });
    // GTK would leave the focus on whatever it finds: the text takes it back.
    {
        let weak = Rc::downgrade(inner);
        popover.connect_closed(move |_| {
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(inner) = weak.upgrade() {
                    focus_content(&inner);
                }
            });
        });
    }
    inner.text_menu.replace(Some(Rc::new(Menu {
        root: root.downgrade(),
        popover,
        copy: copy_action,
    })));
}

/// Draws the selection again when what is in view moves.
fn connect_drawing(inner: &Rc<Inner>) {
    let weak = Rc::downgrade(inner);
    inner
        .selection_area
        .set_draw_func(move |area, context, _, _| {
            if let Some(inner) = weak.upgrade() {
                #[cfg(test)]
                let started = std::time::Instant::now();
                draw(&inner, area, context);
                #[cfg(test)]
                super::select_input::timing::draw(started.elapsed());
            }
        });
    let redraw_later = {
        let weak = Rc::downgrade(inner);
        Rc::new(move || {
            if let Some(inner) = weak.upgrade()
                && selected(&inner).is_some()
            {
                redraw(&inner);
            }
        })
    };
    for scroll in [
        &inner.text_view,
        &inner.hex_scroll,
        inner.document.widget(),
        inner.plugins.document.widget(),
        &inner.plugins.table,
        inner.metadata.widget(),
    ] {
        for adjustment in [scroll.hadjustment(), scroll.vadjustment()] {
            let changed = redraw_later.clone();
            adjustment.connect_value_changed(move |_| changed());
            let changed = redraw_later.clone();
            adjustment.connect_changed(move |_| changed());
        }
    }
    let changed = redraw_later.clone();
    inner
        .store
        .connect_items_changed(move |_, _, _, _| changed());
    inner
        .stack
        .connect_visible_child_notify(move |_| redraw_later());
}

/// The keys, the mouse, the drawing and the context menu.
pub(super) fn connect(root: &gtk::Box, inner: &Rc<Inner>) {
    connect_menu(root, inner);
    connect_drawing(inner);
    // Shortcuts, not key values: they follow the keyboard layout.
    let shortcuts = gtk::ShortcutController::new();
    shortcuts.set_propagation_phase(gtk::PropagationPhase::Capture);
    for (trigger, copying) in [("<Control>a", false), ("<Control>c|<Control>Insert", true)] {
        let weak = Rc::downgrade(inner);
        let action = gtk::CallbackAction::new(move |_, _| {
            let Some(inner) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if keys_are_taken(&inner) {
                return glib::Propagation::Proceed;
            }
            let handled = if !copying {
                select_all(&inner)
            } else if selected(&inner).is_some() {
                copy(&inner);
                true
            } else {
                // A line's own selection, the row of a table.
                false
            };
            if handled {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        shortcuts.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string(trigger),
            Some(action),
        ));
    }
    root.add_controller(shortcuts);

    super::select_input::connect(inner);
}

/// Whether `target` is a widget of the type `kind` or within one.
pub(super) fn within(target: Option<&gtk::Widget>, kind: glib::Type) -> bool {
    target.is_some_and(|target| target.type_().is_a(kind) || target.ancestor(kind).is_some())
}

pub(super) fn on_link(target: Option<&gtk::Widget>) -> bool {
    // GTK tells which link is under the pointer only by the cursor it shows.
    target
        .filter(|target| target.is::<gtk::Label>())
        .and_then(gtk::prelude::WidgetExt::cursor)
        .and_then(|cursor| cursor.name())
        .is_some_and(|name| name == "pointer")
}
