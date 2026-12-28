//! What moves the selection: the mouse (drag with scrolling at the edges,
//! Shift+click, double and triple click) and Shift with the arrows, Page and
//! Home/End keys from the last click. Positions are found from the labels in
//! view (and the rows of the hex view).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::viewer::selection::{Pos, Selection, floor_boundary, word_at, word_step};

use super::controls::{ScrollKey, focus_content, handle_scroll_key, maybe_load_more_text};
use super::formatted::mode_file;
use super::plugin::{DOCUMENT_PAGE, TABLE_PAGE};
use super::selection::{self, has_text, hex_rows, labels, within};
use super::{Inner, hex_scroll_rows, hex_set_top};

/// How often a drag outside the view scrolls it.
const SCROLL_EVERY: Duration = Duration::from_millis(40);
/// How near the edge of the view a drag starts to scroll.
const EDGE: f64 = 8.0;
/// The most a drag scrolls in one step, in pixels.
const FASTEST: f64 = 120.0;
/// How long rows that were just scrolled to take to be there.
const LAID_OUT: Duration = Duration::from_millis(60);
/// How often a key waits for them.
const TRIES: u8 = 8;
/// The most text put into the primary selection (middle click paste).
pub(super) const PRIMARY_LIMIT: u64 = 1024 * 1024;

#[derive(Default)]
pub(super) struct State {
    /// The button is down on the text.
    pressed: Cell<bool>,
    /// The pointer has moved enough to select.
    dragging: Cell<bool>,
    /// What a double or triple click took first: a drag extends by it.
    unit: Cell<Option<(Pos, Pos, Granularity)>>,
    /// Where the pointer is.
    pointer: Cell<(f64, f64)>,
    scroller: RefCell<Option<glib::SourceId>>,
    /// The column (in pixels) that Up and Down keep.
    goal: Cell<Option<f64>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Granularity {
    Word,
    Line,
}

/// A movement of the end of the selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Motion {
    Left,
    Right,
    WordLeft,
    WordRight,
    Up,
    Down,
    PageUp,
    PageDown,
    LineStart,
    LineEnd,
    Start,
    End,
}

/// The movement of Shift with a key, if it is one.
pub(super) fn motion(key: gtk::gdk::Key, modifiers: gtk::gdk::ModifierType) -> Option<Motion> {
    use gtk::gdk::{Key, ModifierType};
    if !modifiers.contains(ModifierType::SHIFT_MASK)
        || modifiers.intersects(ModifierType::ALT_MASK | ModifierType::SUPER_MASK)
    {
        return None;
    }
    let ctrl = modifiers.contains(ModifierType::CONTROL_MASK);
    Some(match key {
        Key::Left | Key::KP_Left if ctrl => Motion::WordLeft,
        Key::Right | Key::KP_Right if ctrl => Motion::WordRight,
        Key::Home | Key::KP_Home if ctrl => Motion::Start,
        Key::End | Key::KP_End if ctrl => Motion::End,
        _ if ctrl => return None,
        Key::Left | Key::KP_Left => Motion::Left,
        Key::Right | Key::KP_Right => Motion::Right,
        Key::Up | Key::KP_Up => Motion::Up,
        Key::Down | Key::KP_Down => Motion::Down,
        Key::Page_Up | Key::KP_Page_Up => Motion::PageUp,
        Key::Page_Down | Key::KP_Page_Down => Motion::PageDown,
        Key::Home | Key::KP_Home => Motion::LineStart,
        Key::End | Key::KP_End => Motion::LineEnd,
        _ => return None,
    })
}

fn page_name(inner: &Inner) -> Option<glib::GString> {
    inner.stack.visible_child_name()
}

fn is_hex(inner: &Inner) -> bool {
    page_name(inner).as_deref() == Some("hex")
}

/// The scrolled window of the page shown.
fn scroller(inner: &Inner) -> Option<gtk::ScrolledWindow> {
    Some(match page_name(inner)?.as_str() {
        "text" => inner.text_view.clone(),
        "hex" => inner.hex_scroll.clone(),
        "document" => inner.document.widget().clone(),
        DOCUMENT_PAGE => inner.plugins.document.widget().clone(),
        TABLE_PAGE => inner.plugins.table.clone(),
        "metadata" => inner.metadata.widget().clone(),
        _ => return None,
    })
}

/// The part of the content that scrolls, in the coordinates of the stack.
fn view(inner: &Inner) -> Option<gtk::graphene::Rect> {
    let scroll = scroller(inner)?;
    let child = scroll.child()?;
    // The viewport: without the scrollbars.
    child.compute_bounds(&inner.stack).and_then(|child| {
        scroll
            .compute_bounds(&inner.stack)
            .and_then(|outer| outer.intersection(&child))
    })
}

/// One line as it is laid out: a part of a label (or a row of the hex view).
/// Only its place is taken; where a character stands is asked of the one line
/// that needs it, as that walks the line.
#[derive(Clone)]
struct Line {
    unit: u64,
    /// The byte of the unit its text starts at.
    base: usize,
    /// The text of the label or row.
    text: Rc<str>,
    /// The bytes of `text` on this line.
    start: usize,
    end: usize,
    /// Where it is, in the coordinates of the stack.
    left: f64,
    right: f64,
    top: f64,
    height: f64,
    glyphs: Glyphs,
}

#[derive(Clone)]
enum Glyphs {
    Label(gtk::pango::LayoutLine),
    /// A row of the hex view.
    Hex {
        view: gtk::TextView,
        stack: gtk::Stack,
        row: i32,
    },
}

/// The left edge, top and height of the character at `column` of a row of the
/// hex view, in the coordinates of the stack.
fn hex_place(
    view: &gtk::TextView,
    stack: &gtk::Stack,
    row: i32,
    column: usize,
) -> Option<(f64, f64, f64)> {
    let iter = view
        .buffer()
        .iter_at_line_offset(row, i32::try_from(column).ok()?)?;
    let found = view.iter_location(&iter);
    let (x, y) = view.buffer_to_window_coords(gtk::TextWindowType::Widget, found.x(), found.y());
    #[allow(clippy::cast_precision_loss)] // Pixels.
    let point = gtk::graphene::Point::new(x as f32, y as f32);
    let point = view.compute_point(stack, &point)?;
    Some((
        f64::from(point.x()),
        f64::from(point.y()),
        f64::from(found.height()),
    ))
}

impl Line {
    /// Where the character at `offset` of the text starts.
    fn x_of(&self, offset: usize) -> f64 {
        let offset = offset.clamp(self.start, self.end);
        match &self.glyphs {
            Glyphs::Label(line) => {
                let index = i32::try_from(offset).unwrap_or(i32::MAX);
                self.left + f64::from(line.index_to_x(index, false)) / f64::from(gtk::pango::SCALE)
            }
            Glyphs::Hex { view, stack, row } => {
                hex_place(view, stack, *row, offset).map_or(self.left, |place| place.0)
            }
        }
    }

    /// The offset in the unit nearest to `x`.
    fn at(&self, x: f64) -> Pos {
        let offset = match &self.glyphs {
            Glyphs::Label(line) => {
                #[allow(clippy::cast_possible_truncation)] // Pixels in Pango units.
                let inside = ((x - self.left) * f64::from(gtk::pango::SCALE)) as i32;
                let hit = line.x_to_index(inside);
                let index = floor_boundary(&self.text, usize::try_from(hit.index()).unwrap_or(0));
                // Past the middle of a character: after it.
                let after = usize::try_from(hit.trailing()).unwrap_or(0);
                index
                    + self.text[index..]
                        .chars()
                        .take(after)
                        .map(char::len_utf8)
                        .sum::<usize>()
            }
            // The rows are ASCII, one column a character.
            Glyphs::Hex { .. } => {
                let (mut low, mut high) = (self.start, self.end);
                while low < high {
                    let middle = usize::midpoint(low, high);
                    if f64::midpoint(self.x_of(middle), self.x_of(middle + 1)) < x {
                        low = middle + 1;
                    } else {
                        high = middle;
                    }
                }
                low
            }
        };
        Pos::new(self.unit, self.base + offset.clamp(self.start, self.end))
    }

    fn holds(&self, pos: Pos) -> bool {
        self.unit == pos.unit
            && pos.col >= self.base + self.start
            && pos.col <= self.base + self.end
    }
}

/// The lines of a label.
fn label_lines(inner: &Inner, unit: u64, base: usize, label: &gtk::Label, lines: &mut Vec<Line>) {
    let Some(origin) = label.compute_point(&inner.stack, &gtk::graphene::Point::new(0.0, 0.0))
    else {
        return;
    };
    let text: Rc<str> = label.text().as_str().into();
    let layout = label.layout();
    let (offset_x, offset_y) = label.layout_offsets();
    let scale = f64::from(gtk::pango::SCALE);
    let mut each = layout.iter();
    loop {
        let Some(line) = each.line_readonly() else {
            break;
        };
        let (_, logical) = each.line_extents();
        let start = usize::try_from(line.start_index())
            .unwrap_or(0)
            .min(text.len());
        let end = (start + usize::try_from(line.length()).unwrap_or(0)).min(text.len());
        let left = f64::from(origin.x()) + f64::from(offset_x) + f64::from(logical.x()) / scale;
        lines.push(Line {
            unit,
            base,
            text: text.clone(),
            start,
            end,
            left,
            right: left + f64::from(logical.width()) / scale,
            top: f64::from(origin.y()) + f64::from(offset_y) + f64::from(logical.y()) / scale,
            height: f64::from(logical.height()) / scale,
            glyphs: Glyphs::Label(line),
        });
        if !each.next_line() {
            break;
        }
    }
}

/// The rows of the hex view as lines.
fn hex_lines(inner: &Inner) -> Vec<Line> {
    let view = &inner.hex_view;
    let mut lines = Vec::new();
    for (row, (offset, text)) in (0..).zip(hex_rows(inner)) {
        let place = |column| hex_place(view, &inner.stack, row, column);
        let (Some((left, top, height)), Some((right, ..))) = (place(0), place(text.len())) else {
            continue;
        };
        lines.push(Line {
            unit: offset,
            base: 0,
            end: text.len(),
            text: text.into(),
            start: 0,
            left,
            right,
            top,
            height,
            glyphs: Glyphs::Hex {
                view: view.clone(),
                stack: inner.stack.clone(),
                row,
            },
        });
    }
    lines
}

/// The lines of the page in view (rows kept ready above and below too).
fn lines(inner: &Inner) -> Vec<Line> {
    if is_hex(inner) {
        return hex_lines(inner);
    }
    let mut lines = Vec::new();
    for (unit, base, label) in labels(inner) {
        label_lines(inner, unit, base, &label, &mut lines);
    }
    lines.sort_by_key(|line| (line.unit, line.base + line.start));
    lines
}

/// The line at or nearest to the height `y`, and of those the one nearest to
/// `x` (the cells of a table stand side by side).
fn nearest(lines: &[Line], x: f64, y: f64) -> Option<&Line> {
    let apart = |from: f64, to: f64, value: f64| (from - value).max(value - to).max(0.0);
    lines.iter().min_by(|a, b| {
        apart(a.top, a.top + a.height - 1.0, y)
            .total_cmp(&apart(b.top, b.top + b.height - 1.0, y))
            .then_with(|| apart(a.left, a.right, x).total_cmp(&apart(b.left, b.right, x)))
    })
}

/// The position under the point (`x`, `y`) of the stack; outside the view, the
/// one at its edge.
fn pos_at(inner: &Inner, x: f64, y: f64) -> Option<(Pos, Rc<str>, usize)> {
    let view = view(inner)?;
    let top = f64::from(view.y()) + 1.0;
    let bottom = top + f64::from(view.height()) - 2.0;
    let y = y.clamp(top, bottom.max(top));
    let lines = lines(inner);
    let line = nearest(&lines, x, y)?;
    Some((line.at(x), line.text.clone(), line.base))
}

/// The word or the line at a position.
fn around(pos: Pos, text: &str, base: usize, granularity: Granularity) -> (Pos, Pos) {
    match granularity {
        Granularity::Word => {
            let (start, end) = word_at(text, pos.col.saturating_sub(base));
            (
                Pos::new(pos.unit, base + start),
                Pos::new(pos.unit, base + end),
            )
        }
        Granularity::Line => (Pos::new(pos.unit, 0), Pos::new(pos.unit, usize::MAX)),
    }
}

/// Moves the end of a drag to the point.
fn drag_to(inner: &Inner, x: f64, y: f64) {
    #[cfg(test)]
    let started = std::time::Instant::now();
    move_end(inner, x, y);
    #[cfg(test)]
    timing::motion(started.elapsed());
}

fn move_end(inner: &Inner, x: f64, y: f64) {
    let Some((pos, text, base)) = pos_at(inner, x, y) else {
        return;
    };
    let Some(current) = inner.selection.get() else {
        return;
    };
    let next = match inner.input.unit.get() {
        Some((start, end, granularity)) => {
            let (from, to) = around(pos, &text, base, granularity);
            if from < start {
                Selection {
                    anchor: end,
                    head: from,
                }
            } else {
                Selection {
                    anchor: start,
                    head: to.max(end),
                }
            }
        }
        None => Selection {
            head: pos,
            ..current
        },
    };
    if next != current {
        selection::set(inner, Some(next));
    }
}

/// How far a drag at this point scrolls in one step, sideways and down.
fn pull(inner: &Inner, x: f64, y: f64) -> (f64, f64) {
    let Some(view) = view(inner) else {
        return (0.0, 0.0);
    };
    let beyond = |value: f64, from: f64, size: f64| {
        let (low, high) = (from + EDGE, from + size - EDGE);
        if value < low {
            (value - low).max(-FASTEST)
        } else if value > high {
            (value - high).min(FASTEST)
        } else {
            0.0
        }
    };
    (
        beyond(x, view.x().into(), view.width().into()),
        beyond(y, view.y().into(), view.height().into()),
    )
}

fn stop_scrolling(inner: &Inner) {
    if let Some(source) = inner.input.scroller.take() {
        source.remove();
    }
}

fn scroll_by(inner: &Rc<Inner>, x: f64, y: f64) {
    let Some(scroll) = scroller(inner) else {
        return;
    };
    let move_by = |adjustment: gtk::Adjustment, by: f64| {
        if by != 0.0 {
            adjustment.set_value(adjustment.value() + by);
        }
    };
    move_by(scroll.hadjustment(), x);
    if is_hex(inner) {
        if y != 0.0 {
            hex_scroll_rows(inner, if y < 0.0 { -1 } else { 1 });
        }
        return;
    }
    move_by(scroll.vadjustment(), y);
    if y != 0.0 {
        maybe_load_more_text(inner);
    }
}

/// Scrolls while the pointer of a drag is at or beyond an edge. The timer runs
/// only then.
fn scroll_at_edges(inner: &Rc<Inner>) {
    let (x, y) = inner.input.pointer.get();
    if pull(inner, x, y) == (0.0, 0.0) {
        stop_scrolling(inner);
        return;
    }
    if inner.input.scroller.borrow().is_some() {
        return;
    }
    let weak = Rc::downgrade(inner);
    let source = glib::timeout_add_local(SCROLL_EVERY, move || {
        let Some(inner) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let (x, y) = inner.input.pointer.get();
        let (by_x, by_y) = pull(&inner, x, y);
        if inner.closed.get() || !inner.input.dragging.get() {
            inner.input.scroller.take();
            return glib::ControlFlow::Break;
        }
        scroll_by(&inner, by_x, by_y);
        drag_to(&inner, x, y);
        glib::ControlFlow::Continue
    });
    inner.input.scroller.replace(Some(source));
}

/// Ends a drag (the button is up, or the view changes).
pub(super) fn release(inner: &Rc<Inner>) {
    inner.input.pressed.set(false);
    inner.input.dragging.set(false);
    stop_scrolling(inner);
}

/// What a press of the main button does; false where there is no text.
fn press(inner: &Rc<Inner>, presses: i32, shift: bool, x: f64, y: f64) -> bool {
    inner.input.goal.set(None);
    let Some((pos, text, base)) = pos_at(inner, x, y) else {
        selection::clear(inner);
        return false;
    };
    inner.input.pressed.set(true);
    inner.input.pointer.set((x, y));
    inner.input.unit.set(None);
    if shift {
        let anchor = inner
            .selection
            .get()
            .map_or_else(|| top_position(inner), |current| current.anchor);
        selection::set(inner, Some(Selection { anchor, head: pos }));
        return true;
    }
    let granularity = match presses {
        1 => None,
        2 => Some(Granularity::Word),
        _ => Some(Granularity::Line),
    };
    let Some(granularity) = granularity else {
        selection::set(inner, Some(Selection::caret(pos)));
        return true;
    };
    let (from, to) = around(pos, &text, base, granularity);
    inner.input.unit.set(Some((from, to, granularity)));
    selection::set(
        inner,
        Some(Selection {
            anchor: from,
            head: to,
        }),
    );
    true
}

/// The clicks and drags on the content.
pub(super) fn connect(inner: &Rc<Inner>) {
    let click = gtk::GestureClick::new();
    click.set_button(0);
    click.set_propagation_phase(gtk::PropagationPhase::Capture);
    let drag = gtk::GestureDrag::new();
    drag.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(inner);
    click.connect_pressed(move |gesture, presses, x, y| {
        let Some(inner) = weak.upgrade() else { return };
        release(&inner);
        let target = inner.stack.pick(x, y, gtk::PickFlags::DEFAULT);
        let target = target.as_ref();
        // Menus, scrolling and buttons (copy a code block) are not the text.
        if within(target, gtk::Popover::static_type())
            || within(target, gtk::Scrollbar::static_type())
            || within(target, gtk::Button::static_type())
        {
            return;
        }
        match gesture.current_button() {
            gtk::gdk::BUTTON_PRIMARY => {
                // A finger scrolls; a link is followed.
                if gesture
                    .current_event_device()
                    .is_some_and(|device| device.source() == gtk::gdk::InputSource::Touchscreen)
                    || selection::on_link(target)
                {
                    selection::clear(&inner);
                    return;
                }
                let shift = gesture
                    .current_event_state()
                    .contains(gtk::gdk::ModifierType::SHIFT_MASK);
                // Claimed at once: the list row and the label would take the
                // drag for themselves.
                if press(&inner, presses, shift, x, y) {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    focus_content(&inner);
                }
            }
            gtk::gdk::BUTTON_SECONDARY => {
                // A link keeps GTK's menu, which opens and copies it.
                if !selection::on_link(target) && selection::popup_at(&inner, x, y) {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                }
            }
            _ => selection::clear(&inner),
        }
    });
    let weak = Rc::downgrade(inner);
    drag.connect_drag_update(move |gesture, dx, dy| {
        let Some(inner) = weak.upgrade() else { return };
        if !inner.input.pressed.get() {
            return;
        }
        let Some((start_x, start_y)) = gesture.start_point() else {
            return;
        };
        if !inner.input.dragging.get() {
            #[allow(clippy::cast_possible_truncation)] // Pixels.
            let moved = inner.stack.drag_check_threshold(0, 0, dx as i32, dy as i32);
            if !moved {
                return;
            }
            inner.input.dragging.set(true);
        }
        let (x, y) = (start_x + dx, start_y + dy);
        inner.input.pointer.set((x, y));
        drag_to(&inner, x, y);
        scroll_at_edges(&inner);
    });
    let weak = Rc::downgrade(inner);
    drag.connect_drag_end(move |_, _, _| {
        let Some(inner) = weak.upgrade() else { return };
        if inner.input.pressed.get() {
            release(&inner);
            selection::publish_primary(&inner);
        }
    });
    inner.stack.add_controller(click.clone());
    inner.stack.add_controller(drag.clone());
    // One claim for both.
    drag.group_with(&click);
}

/// The position the keys start from when nothing was clicked: the start of the
/// top line in view.
fn top_position(inner: &Inner) -> Pos {
    let Some(view) = view(inner) else {
        return Pos::default();
    };
    lines(inner)
        .into_iter()
        .filter(|line| line.top + line.height > f64::from(view.y()) + 1.0)
        .min_by(|a, b| a.top.total_cmp(&b.top).then(a.left.total_cmp(&b.left)))
        .map_or_else(Pos::default, |line| {
            Pos::new(line.unit, line.base + line.start)
        })
}

/// Brings the unit of `pos` into view when its rows are not there.
fn reveal(inner: &Rc<Inner>, unit: u64) {
    let Ok(row) = u32::try_from(unit) else {
        return;
    };
    let scroll_list = |list: &gtk::Widget, row: u32| {
        if let Some(list) = list.downcast_ref::<gtk::ListView>() {
            list.scroll_to(row, gtk::ListScrollFlags::NONE, None);
        } else if let Some(table) = list.downcast_ref::<gtk::ColumnView>() {
            table.scroll_to(row, None, gtk::ListScrollFlags::NONE, None);
        }
    };
    match page_name(inner).as_deref() {
        Some("text") => {
            let found = inner
                .row_places
                .borrow()
                .iter()
                .position(|place| place.0 == unit);
            match found.and_then(|found| u32::try_from(found).ok()) {
                Some(found) => scroll_list(inner.list.upcast_ref(), found),
                None => super::modes::reload_text_at(inner, unit),
            }
        }
        Some("hex") => hex_set_top(inner, unit, true),
        _ => {
            if let Some(child) = scroller(inner).and_then(|scroll| scroll.child()) {
                scroll_list(&child, row);
            }
        }
    }
}

/// Scrolls until the line at `top` of height `height` (stack coordinates) and
/// the column `x` are in view.
fn follow(inner: &Rc<Inner>, x: f64, top: f64, height: f64) {
    let (Some(view), Some(scroll)) = (view(inner), scroller(inner)) else {
        return;
    };
    let short = |from: f64, to: f64, view_from: f64, size: f64| {
        if from < view_from {
            from - view_from
        } else {
            (to - (view_from + size)).max(0.0)
        }
    };
    let down = short(top, top + height, view.y().into(), view.height().into());
    let across = short(x - EDGE, x + EDGE, view.x().into(), view.width().into());
    let horizontal = scroll.hadjustment();
    horizontal.set_value(horizontal.value() + across);
    if down == 0.0 {
        return;
    }
    if is_hex(inner) {
        hex_scroll_rows(inner, if down < 0.0 { -1 } else { 1 });
    } else {
        let vertical = scroll.vadjustment();
        vertical.set_value(vertical.value() + down);
        maybe_load_more_text(inner);
    }
}

/// At the start of a line, shows the line numbers too.
fn show_numbers(inner: &Inner, local: usize) {
    /// No wider than the numbers and margins of a row.
    const MARGIN: f64 = 96.0;
    if let Some(horizontal) = scroller(inner).map(|scroll| scroll.hadjustment())
        && local == 0
        && horizontal.value() < MARGIN
    {
        horizontal.set_value(horizontal.lower());
    }
}

/// Where a movement leads from `head`, or that rows must be scrolled to first.
enum Step {
    To(Pos),
    /// Scroll by these pixels, then try again.
    Scroll(f64),
}

fn step(inner: &Inner, lines: &[Line], head: Pos, motion: Motion) -> Option<Step> {
    // A wrapped line breaks where a row ends: the place belongs to the later
    // row, the end of a line to its last.
    let at = lines
        .iter()
        .rposition(|line| line.holds(head))
        .or_else(|| lines.iter().rposition(|line| line.unit == head.unit))?;
    let line = &lines[at];
    let local = head.col.saturating_sub(line.base).min(line.end);
    let text = &line.text;
    let row = |other: &Line| (other.top - line.top).abs() < other.height.min(line.height) / 2.0;
    Some(match motion {
        Motion::Left | Motion::WordLeft => {
            if local > line.start || local > 0 && motion == Motion::WordLeft {
                let to = if motion == Motion::WordLeft {
                    word_step(text, local, false)
                } else {
                    floor_boundary(text, local - 1)
                };
                Step::To(Pos::new(line.unit, line.base + to))
            } else if let Some(before) = at.checked_sub(1).map(|at| &lines[at]) {
                // The place before the start is the end of what comes before;
                // within one line it is one character further back.
                let end = before.base + before.end;
                let col = if before.unit == line.unit && end == line.base + line.start {
                    before.base + floor_boundary(&before.text, before.end.saturating_sub(1))
                } else {
                    end
                };
                Step::To(Pos::new(before.unit, col))
            } else {
                Step::Scroll(-line.height)
            }
        }
        Motion::Right | Motion::WordRight => {
            if local < line.end {
                let to = if motion == Motion::WordRight {
                    word_step(text, local, true)
                } else {
                    local + text[local..].chars().next().map_or(1, char::len_utf8)
                };
                Step::To(Pos::new(line.unit, line.base + to.min(line.end)))
            } else if let Some(after) = lines.get(at + 1) {
                let start = after.base + after.start;
                let col = if after.unit == line.unit && start == line.base + line.end {
                    start
                        + after.text[after.start..]
                            .chars()
                            .next()
                            .map_or(0, char::len_utf8)
                } else {
                    start
                };
                Step::To(Pos::new(after.unit, col))
            } else {
                Step::Scroll(line.height)
            }
        }
        Motion::LineStart => {
            let first = lines
                .iter()
                .filter(|other| other.unit == line.unit && row(other))
                .min_by(|a, b| a.left.total_cmp(&b.left))?;
            Step::To(Pos::new(line.unit, first.base + first.start))
        }
        Motion::LineEnd => {
            let last = lines
                .iter()
                .filter(|other| other.unit == line.unit && row(other))
                .max_by(|a, b| a.left.total_cmp(&b.left))?;
            Step::To(Pos::new(line.unit, last.base + last.end))
        }
        Motion::Up | Motion::Down => {
            let down = motion == Motion::Down;
            let x = inner.input.goal.get().unwrap_or_else(|| line.x_of(local));
            inner.input.goal.set(Some(x));
            // The next visual line: the nearest below (above), then across.
            let beyond = |other: &&Line| {
                if down {
                    other.top > line.top + line.height / 2.0
                } else {
                    other.top + other.height / 2.0 < line.top
                }
            };
            let next = lines.iter().filter(beyond).min_by(|a, b| {
                (a.top - line.top)
                    .abs()
                    .total_cmp(&(b.top - line.top).abs())
            });
            match next {
                Some(next) => {
                    let found = nearest(lines, x, next.top + next.height / 2.0)?;
                    Step::To(found.at(x))
                }
                None => Step::Scroll(if down { line.height } else { -line.height }),
            }
        }
        Motion::PageUp | Motion::PageDown | Motion::Start | Motion::End => return None,
    })
}

/// Whether the page can scroll further in the direction of `by`.
fn can_scroll(inner: &Inner, by: f64) -> bool {
    if is_hex(inner) {
        let Some(length) = inner.file.borrow().as_ref().map(|file| file.len()) else {
            return false;
        };
        return if by < 0.0 {
            inner.hex_top.get() > 0
        } else {
            inner.hex_top.get() + inner.hex_rows.get() * 16 < length
        };
    }
    let Some(adjustment) = scroller(inner).map(|scroll| scroll.vadjustment()) else {
        return false;
    };
    // Further lines of the file may still be loaded.
    let more = page_name(inner).as_deref() == Some("text")
        && if by < 0.0 {
            inner.first_line.get() > 0
        } else {
            mode_file(inner).is_some_and(|file| inner.next_line.get() < file.progress().line_count)
        };
    more || if by < 0.0 {
        adjustment.value() > adjustment.lower()
    } else {
        adjustment.value() + adjustment.page_size() < adjustment.upper()
    }
}

/// Puts the end of the selection at `head` and shows it.
fn extend_to(inner: &Rc<Inner>, anchor: Pos, head: Pos) {
    selection::set(inner, Some(Selection { anchor, head }));
    let lines = lines(inner);
    let found = lines.iter().rev().find(|line| line.holds(head));
    if let Some(line) = found {
        let local = head.col - line.base;
        follow(inner, line.x_of(local), line.top, line.height);
        show_numbers(inner, local);
        // The line the selection now ends in, for a screen reader.
        let said: String = line.text[line.start..line.end].chars().take(500).collect();
        crate::a11y::announce(&inner.status, &said);
    }
    selection::publish_primary(inner);
}

fn extend_after(inner: &Rc<Inner>, motion: Motion, tries: u8) {
    let weak = Rc::downgrade(inner);
    glib::timeout_add_local_once(LAID_OUT, move || {
        if let Some(inner) = weak.upgrade()
            && !inner.closed.get()
        {
            apply(&inner, motion, tries);
        }
    });
}

/// A page that was scrolled for Page Up or Down.
#[derive(Clone, Copy)]
struct Paged {
    anchor: Pos,
    /// Where the end of the selection was on screen.
    x: f64,
    y: f64,
    /// Its line: unit, first byte and top before scrolling.
    line: (u64, usize, f64),
    /// How far the view was scrolled, in pixels (not in the hex view).
    moved: f64,
}

/// Once the rows of the new page are laid out, takes the position that is
/// where the last one was.
fn take_page(inner: &Rc<Inner>, paged: Paged, tries: u8) {
    let weak = Rc::downgrade(inner);
    glib::timeout_add_local_once(LAID_OUT, move || {
        let Some(inner) = weak.upgrade().filter(|inner| !inner.closed.get()) else {
            return;
        };
        let (unit, start, top) = paged.line;
        // The rows still stand where they were: not laid out yet.
        let waiting = paged.moved != 0.0
            && lines(&inner).iter().any(|line| {
                line.unit == unit
                    && line.base + line.start == start
                    && (line.top - top).abs() < paged.moved.abs() / 2.0
            });
        if waiting && tries > 0 {
            take_page(&inner, paged, tries - 1);
        } else if let Some((pos, ..)) = pos_at(&inner, paged.x, paged.y) {
            extend_to(&inner, paged.anchor, pos);
        }
    });
}

/// Page Up or Down: a page of the view further, at the same place on screen.
fn page_step(inner: &Rc<Inner>, lines: &[Line], line: &Line, anchor: Pos, head: Pos, down: bool) {
    let Some(view) = view(inner) else { return };
    let x = inner
        .input
        .goal
        .get()
        .unwrap_or_else(|| line.x_of(head.col.saturating_sub(line.base)));
    inner.input.goal.set(Some(x));
    let page = (f64::from(view.height()) - line.height).max(line.height);
    let page = if down { page } else { -page };
    let y = line.top + line.height / 2.0;
    if can_scroll(inner, page) {
        let mut moved = 0.0;
        if is_hex(inner) {
            let rows = i64::try_from(inner.hex_rows.get().max(2) - 1).unwrap_or(1);
            hex_scroll_rows(inner, if down { rows } else { -rows });
        } else if let Some(scroll) = scroller(inner) {
            let adjustment = scroll.vadjustment();
            let before = adjustment.value();
            adjustment.set_value(before + page);
            moved = adjustment.value() - before;
            maybe_load_more_text(inner);
        }
        let paged = Paged {
            anchor,
            x,
            y,
            line: (line.unit, line.base + line.start, line.top),
            moved,
        };
        take_page(inner, paged, TRIES);
    } else {
        let found = if down { lines.last() } else { lines.first() };
        if let Some(found) = found {
            let col = found.base + if down { found.end } else { found.start };
            extend_to(inner, anchor, Pos::new(found.unit, col));
        }
    }
}

fn apply(inner: &Rc<Inner>, motion: Motion, tries: u8) {
    let current = inner
        .selection
        .get()
        .unwrap_or_else(|| Selection::caret(top_position(inner)));
    let anchor = current.anchor;
    let mut head = current.head;
    if !matches!(
        motion,
        Motion::Up | Motion::Down | Motion::PageUp | Motion::PageDown
    ) {
        inner.input.goal.set(None);
    }
    if matches!(motion, Motion::Start | Motion::End) {
        let (to, key) = if motion == Motion::Start {
            (Pos::default(), ScrollKey::Start)
        } else {
            (Pos::END, ScrollKey::End)
        };
        selection::set(inner, Some(Selection { anchor, head: to }));
        handle_scroll_key(inner, key);
        selection::publish_primary(inner);
        return;
    }
    let lines = lines(inner);
    // The end of the document is a place only once its last line is there.
    if head.unit == u64::MAX {
        let Some(last) = lines.last() else { return };
        head = Pos::new(last.unit, last.base + last.end);
    }
    let Some(line) = lines
        .iter()
        .rev()
        .find(|line| line.holds(head))
        .or_else(|| lines.iter().find(|line| line.unit == head.unit))
    else {
        // Scrolled away with the plain keys: go back first.
        if tries > 0 {
            selection::set(inner, Some(Selection { anchor, head }));
            reveal(inner, head.unit);
            extend_after(inner, motion, tries - 1);
        }
        return;
    };
    if matches!(motion, Motion::PageUp | Motion::PageDown) {
        page_step(
            inner,
            &lines,
            line,
            anchor,
            head,
            motion == Motion::PageDown,
        );
        return;
    }
    match step(inner, &lines, head, motion) {
        Some(Step::To(pos)) => extend_to(inner, anchor, pos),
        Some(Step::Scroll(by)) if can_scroll(inner, by) && tries > 0 => {
            scroll_by(inner, 0.0, by);
            extend_after(inner, motion, tries - 1);
        }
        // At the end of the document: the end of its last (first) line.
        Some(Step::Scroll(by)) => {
            let found = if by > 0.0 {
                lines.last()
            } else {
                lines.first()
            };
            if let Some(found) = found {
                let col = found.base + if by > 0.0 { found.end } else { found.start };
                extend_to(inner, anchor, Pos::new(found.unit, col));
            }
        }
        None => {}
    }
}

/// Moves the end of the selection with the keys; false when the page shown has
/// no text.
pub(super) fn extend(inner: &Rc<Inner>, motion: Motion) -> bool {
    if !has_text(inner) {
        return false;
    }
    apply(inner, motion, TRIES);
    true
}

/// How long the slowest motion and redraw of a selection took, for the tests.
#[cfg(test)]
pub(crate) mod timing {
    use std::cell::Cell;
    use std::time::Duration;

    thread_local! {
        static MOTION: Cell<Duration> = const { Cell::new(Duration::ZERO) };
        static DRAW: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    }

    pub(crate) fn motion(took: Duration) {
        MOTION.with(|slowest| slowest.set(slowest.get().max(took)));
    }

    pub(crate) fn draw(took: Duration) {
        DRAW.with(|slowest| slowest.set(slowest.get().max(took)));
    }

    /// The slowest motion and redraw since the last call.
    pub(crate) fn take() -> (Duration, Duration) {
        (MOTION.take(), DRAW.take())
    }
}
