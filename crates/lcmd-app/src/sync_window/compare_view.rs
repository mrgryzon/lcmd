//! The side-by-side compare view of the Synchronize window.
//!
//! It is a second page of the window's stack (the first is the results list),
//! opened for the focused row with Enter, a double click, F3 or the context menu
//! item "Compare side by side". Esc returns to the list with the focus on the same
//! row. Opening it inside the window (rather than in a separate window) keeps the
//! list and its focus one keystroke away, which is what "next/previous file with
//! differences" and "Esc to go back" rely on, and matches the F3 viewer, which
//! also opens inside its window.
//!
//! Text files (valid UTF-8 without NUL bytes) are shown as two aligned panes with
//! line numbers, changed hunks coloured, changed characters inside a line marked
//! and the vertical scrolling shared. Changes can be copied one hunk at a time in
//! either direction; the edits live in memory until saved. Anything else (a NUL
//! byte, other encodings, either side) is shown read-only as hex/ASCII rows that
//! contain differing bytes. The pure parts (diff, applying a hunk, binary
//! detection, byte runs) live in `lcmd_core::diff`.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::needless_pass_by_value
)]

use lcmd_core::appearance::skin::Color;
use lcmd_core::appearance::skin::color::TEXT_CONTRAST;
use std::cell::{Cell, RefCell};
use std::fmt::Write as _;
use std::io::Read;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::diff::{
    self, AlignedRow, Direction, Hunk, HunkKind, apply_hunk, char_diff, decode_text, diff_bytes,
    diff_lines, join_lines, line_key, looks_binary, split_lines,
};
use lcmd_core::n_;
use lcmd_core::save::{FileStamp, file_stamp, write_atomic};
use lcmd_core::{CancelToken, DiffItem, DiffStatus, EntryKind, Location, VfsRegistry};
use libadwaita as adw;

use super::selection::Ui;
use crate::i18n::{Fill, gettext};

/// Largest file read for a comparison. A text file over this is not compared;
/// a binary one is compared on its first `TEXT_LIMIT` bytes.
const TEXT_LIMIT: usize = 16 * 1024 * 1024;
/// Bytes per hex row. Eight (not sixteen) so a row with its ASCII column fits a
/// pane of the default window without scrolling.
const HEX_WIDTH: usize = 8;
/// Most differing hex rows shown (the rest is reported in the status line).
const HEX_ROW_CAP: usize = 5_000;
/// Most changed lines that get character-level highlighting.
const INTRA_LINE_CAP: usize = 3_000;
/// Most undo steps kept.
const UNDO_DEPTH: usize = 50;

/// Whether the row can be compared side by side: a plain file on both sides.
/// One-sided rows have nothing to compare against (the list already offers
/// copy and delete for them), and a file against a folder is a type mismatch.
pub(super) fn comparable(item: &DiffItem) -> bool {
    item.status != DiffStatus::TypeMismatch
        && matches!(
            (&item.left, &item.right),
            (Some(left), Some(right))
                if matches!(left.kind, EntryKind::File) && matches!(right.kind, EntryKind::File)
        )
}

// ---------------------------------------------------------------- loading

struct SideInfo {
    stamp: Option<FileStamp>,
    /// Why this side cannot be saved, if it cannot (a message id: translate it
    /// with `gettext` where it is shown).
    read_only: Option<&'static str>,
}

enum Loaded {
    Text {
        left: String,
        right: String,
    },
    Binary {
        left: Vec<u8>,
        right: Vec<u8>,
        truncated: bool,
    },
    TooLarge,
    Failed(String),
}

struct Fetched {
    loaded: Loaded,
    infos: [SideInfo; 2],
}

fn side_info(location: &Location) -> SideInfo {
    match location {
        Location::Local(path) => SideInfo {
            stamp: file_stamp(path).ok(),
            read_only: std::fs::metadata(path)
                .ok()
                .filter(|metadata| metadata.permissions().readonly())
                .map(|_| n_!("the file is read-only")),
        },
        Location::Archive { .. } => SideInfo {
            stamp: None,
            read_only: Some(n_!("files inside archives cannot be saved")),
        },
        Location::Remote { .. } | Location::Virtual { .. } => SideInfo {
            stamp: None,
            read_only: Some(n_!("remote files cannot be saved from here")),
        },
    }
}

/// Reads at most `TEXT_LIMIT` bytes; the flag tells the file was longer.
fn read_side(registry: &VfsRegistry, location: &Location) -> Result<(Vec<u8>, bool), String> {
    let vfs = registry.resolve(location);
    let mut reader = vfs
        .open_read(location)
        .map_err(|error| format!("{location}: {error}"))?;
    let mut data = Vec::new();
    (&mut reader)
        .take(TEXT_LIMIT as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|error| format!("{location}: {error}"))?;
    let truncated = data.len() > TEXT_LIMIT;
    data.truncate(TEXT_LIMIT);
    Ok((data, truncated))
}

fn fetch(registry: &VfsRegistry, left: &Location, right: &Location) -> Fetched {
    let infos = [side_info(left), side_info(right)];
    let loaded = (|| {
        let (left_data, left_truncated) = read_side(registry, left)?;
        let (right_data, right_truncated) = read_side(registry, right)?;
        let truncated = left_truncated || right_truncated;
        let sample = |data: &[u8]| looks_binary(&data[..data.len().min(diff::BINARY_SAMPLE)]);
        if sample(&left_data) || sample(&right_data) {
            return Ok(Loaded::Binary {
                left: left_data,
                right: right_data,
                truncated,
            });
        }
        if truncated {
            return Ok(Loaded::TooLarge);
        }
        Ok::<_, String>(match (decode_text(&left_data), decode_text(&right_data)) {
            (Some(left), Some(right)) => Loaded::Text { left, right },
            _ => Loaded::Binary {
                left: left_data,
                right: right_data,
                truncated: false,
            },
        })
    })()
    .unwrap_or_else(Loaded::Failed);
    Fetched { loaded, infos }
}

// ----------------------------------------------------------------- models

struct Undo {
    side: usize,
    lines: Vec<String>,
    was_dirty: bool,
    current: usize,
}

struct TextModel {
    lines: [Vec<String>; 2],
    hunks: Vec<Hunk>,
    current: usize,
    dirty: [bool; 2],
    undo: Vec<Undo>,
    rows: Vec<AlignedRow>,
    /// First and one-past-last row of each hunk.
    hunk_rows: Vec<Range<usize>>,
}

impl TextModel {
    fn new(left: &str, right: &str) -> Self {
        let mut model = Self {
            lines: [split_lines(left), split_lines(right)],
            hunks: Vec::new(),
            current: 0,
            dirty: [false; 2],
            undo: Vec::new(),
            rows: Vec::new(),
            hunk_rows: Vec::new(),
        };
        model.rediff();
        model
    }

    fn rediff(&mut self) {
        self.hunks = diff_lines(&self.lines[0], &self.lines[1]);
        self.rows = diff::align(self.lines[0].len(), self.lines[1].len(), &self.hunks);
        self.hunk_rows = vec![0..0; self.hunks.len()];
        let mut seen = vec![false; self.hunks.len()];
        for (index, row) in self.rows.iter().enumerate() {
            if let Some(hunk) = row.hunk {
                if !seen[hunk] {
                    seen[hunk] = true;
                    self.hunk_rows[hunk].start = index;
                }
                self.hunk_rows[hunk].end = index + 1;
            }
        }
        self.current = self.current.min(self.hunks.len().saturating_sub(1));
    }

    fn bytes_equal(&self) -> bool {
        self.lines[0].concat() == self.lines[1].concat()
    }
}

struct BinModel {
    data: [Vec<u8>; 2],
    /// Differing byte runs that are displayed.
    runs: Vec<Range<usize>>,
    /// Hex row numbers that are displayed (rows with a difference).
    rows: Vec<usize>,
    current: usize,
    ascii: bool,
    notes: Vec<String>,
}

impl BinModel {
    fn new(left: Vec<u8>, right: Vec<u8>, truncated: bool) -> Self {
        let all = diff_bytes(&left, &right);
        let total = all.len();
        let mut runs = Vec::new();
        let mut rows: Vec<usize> = Vec::new();
        let mut capped = false;
        for run in all {
            let first = run.start / HEX_WIDTH;
            let last = (run.end - 1) / HEX_WIDTH;
            let mut row = first.max(rows.last().map_or(0, |row| row + 1));
            while row <= last {
                if rows.len() >= HEX_ROW_CAP {
                    capped = true;
                    break;
                }
                rows.push(row);
                row += 1;
            }
            let mut shown = run.clone();
            if capped {
                // Keep the part of the run that has rows.
                match rows.last() {
                    Some(&shown_last) if shown_last >= first => {
                        shown.end = shown.end.min((shown_last + 1) * HEX_WIDTH);
                        runs.push(shown);
                    }
                    _ => {}
                }
                break;
            }
            runs.push(shown);
        }
        let mut notes = Vec::new();
        if truncated {
            notes.push(
                gettext("only the first {size} MiB of each file is compared")
                    .fill(&[("size", &(TEXT_LIMIT / (1024 * 1024)))]),
            );
        }
        if capped || runs.len() < total {
            notes.push(
                gettext("only the first {count} differing rows are shown")
                    .fill(&[("count", &HEX_ROW_CAP)]),
            );
        }
        Self {
            data: [left, right],
            runs,
            rows,
            current: 0,
            ascii: false,
            notes,
        }
    }
}

enum Model {
    Empty,
    Message,
    Text(Box<TextModel>),
    Binary(Box<BinModel>),
}

// ------------------------------------------------------------ widgets

struct Pane {
    root: gtk::Box,
    path: gtk::Label,
    gutter: gtk::TextView,
    gutter_scroll: gtk::ScrolledWindow,
    view: gtk::TextView,
    scroll: gtk::ScrolledWindow,
}

impl Pane {
    fn new(table: &gtk::TextTagTable, name: &str) -> Self {
        let view = gtk::TextView::with_buffer(&gtk::TextBuffer::new(Some(table)));
        view.set_widget_name(name);
        view.set_editable(false);
        view.set_cursor_visible(false);
        view.set_monospace(true);
        view.set_wrap_mode(gtk::WrapMode::None);
        view.set_left_margin(6);
        view.set_right_margin(6);
        let gutter = gtk::TextView::with_buffer(&gtk::TextBuffer::new(Some(table)));
        gutter.set_widget_name(&format!("{name}-gutter"));
        gutter.set_editable(false);
        gutter.set_cursor_visible(false);
        gutter.set_monospace(true);
        gutter.set_can_focus(false);
        gutter.set_can_target(false);
        // The line numbers repeat what the text view says.
        crate::a11y::hide(&gutter);
        gutter.set_justification(gtk::Justification::Right);
        gutter.set_left_margin(6);
        gutter.set_right_margin(6);
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_child(Some(&view));
        scroll.set_hexpand(true);
        scroll.set_vexpand(true);
        scroll.set_has_frame(true);
        let gutter_scroll = gtk::ScrolledWindow::new();
        gutter_scroll.set_child(Some(&gutter));
        gutter_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::External);
        gutter_scroll.set_propagate_natural_width(true);
        gutter_scroll.set_has_frame(true);
        let path = gtk::Label::new(None);
        path.set_xalign(0.0);
        path.set_ellipsize(gtk::pango::EllipsizeMode::Start);
        path.add_css_class("dim-label");
        // The path above a pane names its text.
        crate::a11y::labelled_by(&view, &path);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        row.append(&gutter_scroll);
        row.append(&scroll);
        row.set_vexpand(true);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 4);
        root.set_hexpand(true);
        root.append(&path);
        root.append(&row);
        Self {
            root,
            path,
            gutter,
            gutter_scroll,
            view,
            scroll,
        }
    }

    fn buffer(&self) -> gtk::TextBuffer {
        self.view.buffer()
    }

    /// Makes the gutter wide enough for `digits` characters.
    fn fit_gutter(&self, digits: usize) {
        let character = self.gutter.create_pango_layout(Some("0")).pixel_size().0;
        let width = character * i32::try_from(digits).unwrap_or(8) + 16;
        self.gutter_scroll.set_min_content_width(width);
    }

    fn gutter_buffer(&self) -> gtk::TextBuffer {
        self.gutter.buffer()
    }
}

/// Which part of the text a tag colours.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TagLayer {
    /// The whole line (`paragraph-background`).
    Line,
    /// The changed characters (`background`).
    Characters,
    /// The text itself (`foreground`).
    Text,
}

/// The tags of the compare view from low to high priority: name, layer, the
/// Adwaita named colour and its opacity. Named colours follow the light, dark
/// and high-contrast styles; `contrast_tests.rs` checks every entry.
pub(crate) const TAGS: &[(&str, TagLayer, &str, f32)] = &[
    ("left-only", TagLayer::Line, "error_bg_color", 0.22),
    ("right-only", TagLayer::Line, "success_bg_color", 0.22),
    ("changed", TagLayer::Line, "accent_bg_color", 0.20),
    ("filler", TagLayer::Line, "window_fg_color", 0.15),
    ("cur-left-only", TagLayer::Line, "error_bg_color", 0.50),
    ("cur-right-only", TagLayer::Line, "success_bg_color", 0.50),
    ("cur-changed", TagLayer::Line, "accent_bg_color", 0.46),
    ("intra-left", TagLayer::Characters, "error_bg_color", 0.55),
    (
        "intra-right",
        TagLayer::Characters,
        "success_bg_color",
        0.55,
    ),
    ("bin-diff", TagLayer::Characters, "warning_bg_color", 0.38),
    ("bin-cur", TagLayer::Characters, "warning_bg_color", 0.60),
    ("dim", TagLayer::Text, "window_fg_color", 0.75),
];

/// The named colour `name` in the style of `widget`, with opacity `alpha`.
#[allow(deprecated)]
pub(crate) fn named_color(
    widget: &impl IsA<gtk::Widget>,
    name: &str,
    alpha: f32,
) -> gtk::gdk::RGBA {
    let mut color = widget
        .style_context()
        .lookup_color(name)
        .unwrap_or_else(|| gtk::gdk::RGBA::new(0.5, 0.5, 0.5, 1.0));
    color.set_alpha(color.alpha() * alpha);
    color
}

/// The colour of the tag `name` in the style of `widget`: its entry of [`TAGS`],
/// a fill being made weaker while the text of the view would be hard to read
/// on it (a skin may give fills that are darker or brighter than Adwaita's).
pub(crate) fn tag_color(widget: &impl IsA<gtk::Widget>, name: &str) -> gtk::gdk::RGBA {
    let Some((_, layer, color, alpha)) = TAGS.iter().find(|tag| tag.0 == name) else {
        return gtk::gdk::RGBA::new(0.5, 0.5, 0.5, 1.0);
    };
    let mut fill = named_color(widget, color, *alpha);
    if *layer == TagLayer::Text {
        return fill;
    }
    let read = |name: &str| core_color(named_color(widget, name, 1.0));
    let mut under = read("view_bg_color");
    // Changed characters sit on the tint of their line.
    let line = match name {
        "intra-left" => Some("left-only"),
        "intra-right" => Some("right-only"),
        _ => None,
    };
    if let Some(line) = line {
        under = core_color(tag_color(widget, line)).over(under);
    }
    let text = read("view_fg_color");
    for _ in 0..20 {
        if text.contrast(core_color(fill).over(under)) >= TEXT_CONTRAST {
            break;
        }
        fill.set_alpha(fill.alpha() * 0.9);
    }
    fill
}

fn core_color(color: gtk::gdk::RGBA) -> Color {
    let channel = |value: f32| {
        // Clamped first, so the conversion cannot truncate or wrap.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let byte = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        byte
    };
    Color {
        red: channel(color.red()),
        green: channel(color.green()),
        blue: channel(color.blue()),
        alpha: channel(color.alpha()),
    }
}

/// Sets the colours of the tags in `table` from the style of `widget`.
fn colour_tags(table: &gtk::TextTagTable, widget: &impl IsA<gtk::Widget>) {
    for (name, layer, ..) in TAGS {
        let Some(tag) = table.lookup(name) else {
            continue;
        };
        let rgba = tag_color(widget, name);
        match layer {
            TagLayer::Line => tag.set_paragraph_background_rgba(Some(&rgba)),
            TagLayer::Characters => tag.set_background_rgba(Some(&rgba)),
            TagLayer::Text => tag.set_foreground_rgba(Some(&rgba)),
        }
    }
}

/// Creates the tags (low to high priority); the colours follow the style.
fn tag_table(widget: &impl IsA<gtk::Widget>) -> gtk::TextTagTable {
    let table = gtk::TextTagTable::new();
    for (name, ..) in TAGS {
        table.add(&gtk::TextTag::builder().name(*name).build());
    }
    colour_tags(&table, widget);
    let weak_table = table.downgrade();
    let weak_widget = widget.upcast_ref::<gtk::Widget>().downgrade();
    let recolour = move || {
        if let (Some(table), Some(widget)) = (weak_table.upgrade(), weak_widget.upgrade()) {
            colour_tags(&table, &widget);
        }
    };
    // The notification comes before the widget's style has the new colours:
    // read them once the main loop is idle.
    let later = move || {
        glib::idle_add_local_once(recolour.clone());
    };
    let manager = libadwaita::StyleManager::default();
    let again = later.clone();
    manager.connect_dark_notify(move |_| again());
    let skin = later.clone();
    let alive = table.downgrade();
    crate::appearance::skins::on_change(move || {
        skin();
        alive.upgrade().is_some()
    });
    manager.connect_high_contrast_notify(move |_| later());
    table
}

const CURRENT_TAGS: [&str; 3] = ["cur-left-only", "cur-right-only", "cur-changed"];

fn line_iter(buffer: &gtk::TextBuffer, line: usize) -> gtk::TextIter {
    buffer
        .iter_at_line(line as i32)
        .unwrap_or_else(|| buffer.end_iter())
}

/// Tags whole rows `rows` (one call, however many rows).
fn tag_rows(buffer: &gtk::TextBuffer, tag: &str, rows: Range<usize>) {
    if rows.is_empty() {
        return;
    }
    let start = line_iter(buffer, rows.start);
    let end = if rows.end as i32 >= buffer.line_count() {
        buffer.end_iter()
    } else {
        line_iter(buffer, rows.end)
    };
    buffer.apply_tag_by_name(tag, &start, &end);
}

fn tag_chars(buffer: &gtk::TextBuffer, tag: &str, line: usize, chars: Range<usize>) {
    if let (Some(start), Some(end)) = (
        buffer.iter_at_line_offset(line as i32, chars.start as i32),
        buffer.iter_at_line_offset(line as i32, chars.end as i32),
    ) {
        buffer.apply_tag_by_name(tag, &start, &end);
    }
}

fn clear_tags(buffer: &gtk::TextBuffer, names: &[&str]) {
    let (start, end) = buffer.bounds();
    for name in names {
        buffer.remove_tag_by_name(name, &start, &end);
    }
}

/// A line as shown: characters GTK would treat as line breaks are replaced by
/// visible symbols (one character for one, so offsets stay valid).
fn display_line(line: &str) -> String {
    line_key(line)
        .chars()
        .map(|c| match c {
            '\r' => '\u{240d}',
            '\u{2028}' | '\u{2029}' | '\u{85}' => '\u{b6}',
            other => other,
        })
        .collect()
}

fn link_adjustments(adjustments: &[gtk::Adjustment]) {
    for (index, adjustment) in adjustments.iter().enumerate() {
        let others: Vec<gtk::Adjustment> = adjustments
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != index)
            .map(|(_, adjustment)| adjustment.clone())
            .collect();
        adjustment.connect_value_changed(move |adjustment| {
            for other in &others {
                if (other.value() - adjustment.value()).abs() > 0.5 {
                    other.set_value(adjustment.value());
                }
            }
        });
    }
}

struct Buttons {
    back: gtk::Button,
    prev_file: gtk::Button,
    next_file: gtk::Button,
    prev_change: gtk::Button,
    next_change: gtk::Button,
    copy_right: gtk::Button,
    copy_left: gtk::Button,
    undo: gtk::Button,
    save: gtk::Button,
    ascii: gtk::ToggleButton,
}

fn toolbar_button(label: &str, tooltip: &str, name: &str) -> gtk::Button {
    let button = gtk::Button::with_label(label);
    button.set_tooltip_text(Some(tooltip));
    button.set_widget_name(name);
    button.set_focus_on_click(false);
    button
}

/// A [`toolbar_button`] with an icon that shows the direction; `name` tells the
/// two buttons with the same label apart for a screen reader.
fn icon_toolbar_button(
    icon: &str,
    label: &str,
    name: &str,
    tooltip: &str,
    widget_name: &str,
) -> gtk::Button {
    let button = toolbar_button("", tooltip, widget_name);
    let content = adw::ButtonContent::new();
    content.set_icon_name(icon);
    content.set_label(label);
    button.set_child(Some(&content));
    button.update_property(&[gtk::accessible::Property::Label(name)]);
    button
}

// ------------------------------------------------------------ the view

struct Inner {
    window: glib::WeakRef<gtk::Widget>,
    stack: gtk::Stack,
    ui: Ui,
    list_status: gtk::Label,
    registry: Arc<VfsRegistry>,
    body: gtk::Stack,
    message: gtk::Label,
    title: gtk::Label,
    status: gtk::Label,
    left: Pane,
    right: Pane,
    buttons: Buttons,
    model: RefCell<Model>,
    infos: RefCell<[SideInfo; 2]>,
    /// The list row being compared.
    index: Cell<Option<usize>>,
    generation: Cell<u64>,
    note: RefCell<String>,
    /// The window may close even with unsaved edits (they were just resolved).
    allow_close: Cell<bool>,
    /// Set when the view shows one pair of files outside a synchronization
    /// ("Compare by content"): going back runs this instead of returning to
    /// the list.
    standalone: RefCell<Option<Rc<dyn Fn()>>>,
}

thread_local! {
    /// Every compare view built so far, for [`discard_unsaved`].
    static VIEWS: RefCell<Vec<std::rc::Weak<Inner>>> = const { RefCell::new(Vec::new()) };
}

/// The compare views on screen (a page or a window) that have unsaved edits,
/// only those inside the window `within` when it is given.
fn unsaved_views(within: Option<&gtk::Window>) -> Vec<Compare> {
    VIEWS.with_borrow(|views| {
        views
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .map(|inner| Compare { inner })
            .filter(|view| {
                let shown = view.inner.window.upgrade().is_some_and(|widget| {
                    widget.root().is_some_and(|root| {
                        root.is_visible()
                            && within.is_none_or(|window| {
                                root.downcast_ref::<gtk::Window>() == Some(window)
                            })
                    })
                });
                shown && view.close_needs_answer()
            })
            .collect()
    })
}

/// Whether any compare view (see [`unsaved_views`]) has edits that closing
/// would lose (Quit and closing a main window ask).
pub(crate) fn has_unsaved(within: Option<&gtk::Window>) -> bool {
    !unsaved_views(within).is_empty()
}

/// Lets every compare view close without asking about its edits: the user has
/// agreed to lose them.
pub(crate) fn discard_unsaved(within: Option<&gtk::Window>) {
    for view in unsaved_views(within) {
        view.inner.allow_close.set(true);
    }
}

/// The compare view; cheap to clone.
#[derive(Clone)]
pub(super) struct Compare {
    inner: Rc<Inner>,
}

/// Builds the compare page, adds it to `stack` and wires the open actions and
/// the keys.
pub(super) fn install(
    window: &gtk::Widget,
    stack: &gtk::Stack,
    ui: &Ui,
    list_status: &gtk::Label,
    registry: Arc<VfsRegistry>,
) -> Compare {
    let table = tag_table(window);
    let left = Pane::new(&table, "compare-left");
    let right = Pane::new(&table, "compare-right");
    link_adjustments(&[
        left.scroll.vadjustment(),
        right.scroll.vadjustment(),
        left.gutter_scroll.vadjustment(),
        right.gutter_scroll.vadjustment(),
    ]);
    link_adjustments(&[left.scroll.hadjustment(), right.scroll.hadjustment()]);

    // Translators: the labels of the buttons above the compared files must stay
    // short; an icon or arrow shows the direction. The tooltips name the (fixed)
    // shortcuts.
    let buttons = Buttons {
        back: toolbar_button(
            &gettext("Back"),
            &gettext("Back to the list (Esc)"),
            "compare-back",
        ),
        prev_file: icon_toolbar_button(
            "go-previous-symbolic",
            &gettext("File"),
            &gettext("Previous file"),
            &gettext("Previous file with differences (Ctrl+Alt+Up, Alt+Page Up)"),
            "compare-prev-file",
        ),
        next_file: icon_toolbar_button(
            "go-next-symbolic",
            &gettext("File"),
            &gettext("Next file"),
            &gettext("Next file with differences (Ctrl+Alt+Down, Alt+Page Down)"),
            "compare-next-file",
        ),
        prev_change: icon_toolbar_button(
            "go-up-symbolic",
            &gettext("Change"),
            &gettext("Previous change"),
            &gettext("Previous change (Alt+Up, Shift+F7)"),
            "compare-prev-change",
        ),
        next_change: icon_toolbar_button(
            "go-down-symbolic",
            &gettext("Change"),
            &gettext("Next change"),
            &gettext("Next change (Alt+Down, F7)"),
            "compare-next-change",
        ),
        copy_right: toolbar_button(
            &gettext("Copy \u{2192}"),
            &gettext("Copy this change from left to right (Alt+Right)"),
            "compare-copy-right",
        ),
        copy_left: toolbar_button(
            &gettext("\u{2190} Copy"),
            &gettext("Copy this change from right to left (Alt+Left)"),
            "compare-copy-left",
        ),
        undo: toolbar_button(
            &gettext("Undo"),
            &gettext("Undo the last copied change (Ctrl+Z)"),
            "compare-undo",
        ),
        save: toolbar_button(
            &gettext("Save"),
            &gettext("Save the modified files (Ctrl+S)"),
            "compare-save",
        ),
        ascii: gtk::ToggleButton::with_label(&gettext("ASCII")),
    };
    buttons.ascii.set_widget_name("compare-ascii");
    buttons.ascii.set_focus_on_click(false);
    buttons
        .ascii
        .set_tooltip_text(Some(&gettext("Show ASCII text instead of hex (Ctrl+H)")));
    buttons.save.add_css_class("suggested-action");

    let separator = || gtk::Separator::new(gtk::Orientation::Vertical);
    let toolbar = adw::WrapBox::new();
    toolbar.set_child_spacing(6);
    toolbar.set_line_spacing(6);
    toolbar.append(&buttons.back);
    toolbar.append(&separator());
    toolbar.append(&buttons.prev_file);
    toolbar.append(&buttons.next_file);
    toolbar.append(&separator());
    toolbar.append(&buttons.prev_change);
    toolbar.append(&buttons.next_change);
    toolbar.append(&separator());
    toolbar.append(&buttons.copy_right);
    toolbar.append(&buttons.copy_left);
    toolbar.append(&buttons.undo);
    toolbar.append(&buttons.save);
    toolbar.append(&buttons.ascii);

    let title = gtk::Label::new(None);
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    title.add_css_class("heading");
    title.set_widget_name("compare-title");
    let status = gtk::Label::new(None);
    status.set_xalign(1.0);
    status.set_wrap(true);
    status.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    status.set_width_chars(20);
    status.add_css_class("dim-label");
    status.set_widget_name("compare-status");
    let heading = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    heading.append(&title);
    heading.append(&status);

    let panes = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    panes.set_homogeneous(true);
    panes.append(&left.root);
    panes.append(&right.root);
    let message = gtk::Label::new(None);
    message.set_wrap(true);
    message.set_widget_name("compare-message");
    let body = gtk::Stack::new();
    body.set_vexpand(true);
    body.add_named(&panes, Some("panes"));
    body.add_named(&message, Some("message"));

    let page = gtk::Box::new(gtk::Orientation::Vertical, 8);
    page.set_margin_start(12);
    page.set_margin_end(12);
    page.set_margin_top(12);
    page.set_margin_bottom(12);
    page.set_widget_name("compare-page");
    page.append(&toolbar);
    page.append(&heading);
    page.append(&body);
    stack.add_named(&page, Some("compare"));

    let compare = Compare {
        inner: Rc::new(Inner {
            window: window.downgrade(),
            stack: stack.clone(),
            ui: ui.clone(),
            list_status: list_status.clone(),
            registry,
            body,
            message,
            title,
            status,
            left,
            right,
            buttons,
            model: RefCell::new(Model::Empty),
            infos: RefCell::new([
                SideInfo {
                    stamp: None,
                    read_only: None,
                },
                SideInfo {
                    stamp: None,
                    read_only: None,
                },
            ]),
            index: Cell::new(None),
            generation: Cell::new(0),
            note: RefCell::new(String::new()),
            allow_close: Cell::new(false),
            standalone: RefCell::new(None),
        }),
    };
    VIEWS.with_borrow_mut(|views| {
        views.retain(|view| view.upgrade().is_some());
        views.push(Rc::downgrade(&compare.inner));
    });
    compare.wire();
    // Closed with its page or window: what is still being read is dropped. Text
    // views that are filled after they left the screen can abort GTK.
    window.connect_unrealize(compare.weakly(|me, _| {
        let generation = &me.inner.generation;
        generation.set(generation.get() + 1);
    }));
    compare
}

impl Compare {
    /// `run` with this view and the value of a signal, as long as the view
    /// exists: its widgets must not hold it, as it holds them.
    fn weakly<T>(&self, run: impl Fn(&Self, &T) + 'static) -> impl Fn(&T) + 'static {
        let weak = Rc::downgrade(&self.inner);
        move |value| {
            if let Some(inner) = weak.upgrade() {
                run(&Self { inner }, value);
            }
        }
    }

    fn active(&self) -> bool {
        self.inner.ui.compare_open.get()
    }

    fn dirty(&self) -> bool {
        matches!(&*self.inner.model.borrow(), Model::Text(text) if text.dirty != [false; 2])
    }

    fn wire(&self) {
        let inner = &self.inner;
        let click = |button: &gtk::Button, run: fn(&Self)| {
            button.connect_clicked(self.weakly(move |me, _| run(me)));
        };
        click(&inner.buttons.back, Self::back);
        click(&inner.buttons.prev_file, |me| me.step_file(-1));
        click(&inner.buttons.next_file, |me| me.step_file(1));
        click(&inner.buttons.prev_change, |me| me.step_change(-1));
        click(&inner.buttons.next_change, |me| me.step_change(1));
        click(&inner.buttons.copy_right, |me| {
            me.copy_change(Direction::LeftToRight);
        });
        click(&inner.buttons.copy_left, |me| {
            me.copy_change(Direction::RightToLeft);
        });
        click(&inner.buttons.undo, Self::undo);
        click(&inner.buttons.save, |me| {
            me.save();
        });
        {
            let toggled = self.weakly(|me, button: &gtk::ToggleButton| {
                if let Model::Binary(bin) = &mut *me.inner.model.borrow_mut() {
                    bin.ascii = button.is_active();
                }
                me.render(false);
            });
            inner.buttons.ascii.connect_toggled(toggled);
        }
        // Enter and double click on a row, and the context menu item.
        {
            let activated = self.weakly(|me, position: &u32| {
                if let Some(index) = me.inner.ui.results.index_at(*position) {
                    me.open_row(index);
                }
            });
            inner
                .ui
                .results
                .view
                .connect_activate(move |_, position| activated(&position));
        }
        if let Some(action) = inner
            .ui
            .group
            .lookup_action("compare")
            .and_downcast::<gio::SimpleAction>()
        {
            action.connect_activate({
                let compare = self.weakly(|me, (): &()| {
                    let row = me
                        .inner
                        .ui
                        .menu_row
                        .take()
                        .or_else(|| me.focused_row_index());
                    if let Some(index) = row {
                        me.open_row(index);
                    }
                });
                move |_, _| compare(&())
            });
        }
        self.install_shortcuts();
    }

    fn install_shortcuts(&self) {
        let Some(window) = self.inner.window.upgrade() else {
            return;
        };
        let controller = gtk::ShortcutController::new();
        controller.set_propagation_phase(gtk::PropagationPhase::Capture);
        let add = |triggers: &[&str], in_view: bool, run: fn(&Self)| {
            for trigger in triggers {
                let weak = Rc::downgrade(&self.inner);
                controller.add_shortcut(gtk::Shortcut::new(
                    gtk::ShortcutTrigger::parse_string(trigger),
                    Some(gtk::CallbackAction::new(move |_, _| {
                        let Some(me) = weak.upgrade().map(|inner| Self { inner }) else {
                            return glib::Propagation::Proceed;
                        };
                        if me.active() != in_view {
                            return glib::Propagation::Proceed;
                        }
                        run(&me);
                        glib::Propagation::Stop
                    })),
                ));
            }
        };
        add(&["Escape"], true, Self::back);
        add(&["<Alt>Down", "F7"], true, |me| me.step_change(1));
        add(&["<Alt>Up", "<Shift>F7"], true, |me| me.step_change(-1));
        add(&["<Control><Alt>Down", "<Alt>Page_Down"], true, |me| {
            me.step_file(1);
        });
        add(&["<Control><Alt>Up", "<Alt>Page_Up"], true, |me| {
            me.step_file(-1);
        });
        add(&["<Alt>Right"], true, |me| {
            me.copy_change(Direction::LeftToRight);
        });
        add(&["<Alt>Left"], true, |me| {
            me.copy_change(Direction::RightToLeft);
        });
        add(&["<Control>s"], true, |me| {
            me.save();
        });
        add(&["<Control>z"], true, Self::undo);
        add(&["<Control>h"], true, |me| {
            if me.inner.buttons.ascii.is_visible() {
                let button = &me.inner.buttons.ascii;
                button.set_active(!button.is_active());
            }
        });
        // Enter on a focused list row opens it. (Without this the window's
        // default button, Compare, would run again.) Other focus keeps Enter.
        for trigger in ["Return", "KP_Enter"] {
            let weak = Rc::downgrade(&self.inner);
            controller.add_shortcut(gtk::Shortcut::new(
                gtk::ShortcutTrigger::parse_string(trigger),
                Some(gtk::CallbackAction::new(move |_, _| {
                    let Some(me) = weak.upgrade().map(|inner| Self { inner }) else {
                        return glib::Propagation::Proceed;
                    };
                    if me.active() {
                        return glib::Propagation::Proceed;
                    }
                    match me.focused_row() {
                        Some(index) => {
                            me.open_row(index);
                            glib::Propagation::Stop
                        }
                        None => glib::Propagation::Proceed,
                    }
                })),
            ));
        }
        window.add_controller(controller);
    }

    /// The index of the list row that has the keyboard focus.
    fn focused_row(&self) -> Option<usize> {
        let window = self.inner.window.upgrade()?;
        super::selection::focus_of(&window)
            .and_then(|focus| self.inner.ui.results.row_of(&focus))
            .map(|(_, index)| index)
    }

    /// The index of the focused list row, or of the only selected row.
    fn focused_row_index(&self) -> Option<usize> {
        self.focused_row().or_else(|| {
            let selected = self.inner.ui.results.selected_indices();
            (selected.len() == 1).then(|| selected[0])
        })
    }

    // ---- opening and leaving

    /// A message for the user next to the list's Compare button.
    fn set_list_note(&self, note: &str) {
        self.inner.list_status.set_label(note);
    }

    fn open_row(&self, index: usize) {
        {
            let state = self.inner.ui.state.borrow();
            let Some(item) = state.items.get(index) else {
                return;
            };
            if !comparable(item) {
                drop(state);
                self.set_list_note(&gettext(
                    "side-by-side compare needs a file on both sides (use the copy or delete actions for this row)",
                ));
                return;
            }
            if state.row_options.is_none() {
                drop(state);
                self.set_list_note(&gettext("wait for the comparison to finish"));
                return;
            }
        }
        let me = self.clone();
        self.confirm_leave(move || me.load(index, None));
    }

    /// Runs `proceed` now, or after the user resolved unsaved edits.
    fn confirm_leave(&self, proceed: impl FnOnce() + 'static) {
        if !self.dirty() {
            proceed();
            return;
        }
        let Some(window) = self.inner.window.upgrade() else {
            return;
        };
        let body = match &*self.inner.model.borrow() {
            Model::Text(text) => match text.dirty {
                [true, true] => gettext("Both sides have unsaved changes."),
                [true, false] => gettext("The left side has unsaved changes."),
                _ => gettext("The right side has unsaved changes."),
            },
            _ => gettext("The files have unsaved changes."),
        };
        let alert = crate::dialogs::question_dialog::QuestionDialog::new(
            Some(&gettext("Save changes?")),
            Some(&body),
        );
        alert.set_widget_name("compare-save-prompt");
        alert.add_response("cancel", &gettext("Cancel"));
        alert.add_response("discard", &gettext("Discard"));
        alert.add_response("save", &gettext("Save"));
        alert.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        alert.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("save"));
        alert.set_close_response("cancel");
        let proceed = RefCell::new(Some(proceed));
        let me = self.clone();
        alert.connect_response(None, move |_, response| {
            let go = match response {
                "save" => me.save(),
                "discard" => {
                    me.discard_edits();
                    true
                }
                _ => false,
            };
            if go && let Some(proceed) = proceed.borrow_mut().take() {
                proceed();
            }
        });
        alert.present(Some(&window));
    }

    fn discard_edits(&self) {
        if let Model::Text(text) = &mut *self.inner.model.borrow_mut() {
            text.dirty = [false; 2];
        }
        crate::window::logout::changed();
    }

    /// Whether closing the window or page must first ask about unsaved edits.
    pub(super) fn close_needs_answer(&self) -> bool {
        !self.inner.allow_close.get() && self.active() && self.dirty()
    }

    /// For a close request of the window or page: true when closing must
    /// wait for the answer of the "Save changes?" question; `close` then
    /// runs once the edits are resolved.
    pub(super) fn close_request(&self, close: impl FnOnce() + 'static) -> bool {
        if !self.close_needs_answer() {
            return false;
        }
        let me = self.clone();
        self.confirm_leave(move || {
            me.inner.allow_close.set(true);
            close();
        });
        true
    }

    fn back(&self) {
        let me = self.clone();
        let standalone = self.inner.standalone.borrow().clone();
        match standalone {
            Some(close) => self.confirm_leave(move || {
                me.inner.allow_close.set(true);
                close();
            }),
            None => self.confirm_leave(move || me.leave()),
        }
    }

    /// Shows list row 0 as the only content: the view of "Compare by content".
    /// There is no list to go back to, so Back and Esc run `close`, and the
    /// buttons that step through files are hidden.
    pub(super) fn open_alone(&self, close: Rc<dyn Fn()>) {
        let buttons = &self.inner.buttons;
        for button in [&buttons.back, &buttons.prev_file, &buttons.next_file] {
            button.set_visible(false);
        }
        // The separators around them go too (the first two of the toolbar).
        let mut separators = 0;
        let mut child = buttons.back.parent().and_then(|bar| bar.first_child());
        while let Some(widget) = child {
            if widget.is::<gtk::Separator>() && separators < 2 {
                widget.set_visible(false);
                separators += 1;
            }
            child = widget.next_sibling();
        }
        *self.inner.standalone.borrow_mut() = Some(close);
        // Something must hold the focus while the files load, or Esc goes to
        // the hidden panels instead of this view.
        self.inner.message.set_focusable(true);
        self.load(0, None);
    }

    /// Puts the keyboard focus into the view: the text while shown, else the
    /// loading message.
    pub(super) fn focus_content(&self) {
        let inner = &self.inner;
        if inner.body.visible_child_name().as_deref() == Some("panes") {
            inner.left.view.grab_focus();
        } else {
            inner.message.grab_focus();
        }
    }

    fn leave(&self) {
        let inner = &self.inner;
        inner.generation.set(inner.generation.get() + 1);
        inner.ui.compare_open.set(false);
        inner.stack.set_visible_child_name("list");
        *inner.model.borrow_mut() = Model::Empty;
        // Focus the same row, or the next visible one when the filter hid it.
        let results = &inner.ui.results;
        let target = inner
            .index
            .get()
            .and_then(|start| results.position_near(start));
        if target.is_none() {
            // Nothing is listed any more: the first control of the page.
            inner.stack.child_focus(gtk::DirectionType::TabForward);
        }
        if let Some(position) = target {
            results.focus_position(position);
            // A closing "Save changes?" dialog hands the focus back to what had
            // it before, a moment later; take it again.
            let me = self.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
                if !me.active() {
                    me.inner.ui.results.focus_position(position);
                }
            });
        }
    }

    /// The next file with differences from row `from`, in the order listed.
    fn neighbour(&self, from: usize, delta: i32) -> Option<usize> {
        let results = &self.inner.ui.results;
        let state = self.inner.ui.state.borrow();
        let mut position = results.position_near(from)?;
        // A row the filters hid sits between its neighbours: the one that
        // follows it already counts as a step forward.
        let shown = results.is_shown(&state, from);
        if !shown && delta > 0 && results.index_at(position).is_some_and(|index| index < from) {
            return None;
        }
        let mut step_first = shown || delta < 0;
        loop {
            if step_first {
                position = if delta > 0 {
                    position.checked_add(1)?
                } else {
                    position.checked_sub(1)?
                };
            }
            step_first = true;
            let current = results.index_at(position)?;
            let item = state.items.get(current)?;
            if current != from && comparable(item) && item.status != DiffStatus::Same {
                return Some(current);
            }
        }
    }

    fn step_file(&self, delta: i32) {
        if self.inner.standalone.borrow().is_some() {
            return;
        }
        let Some(index) = self.inner.index.get() else {
            return;
        };
        let Some(next) = self.neighbour(index, delta) else {
            *self.inner.note.borrow_mut() = if delta > 0 {
                gettext("no further file with differences")
            } else {
                gettext("no earlier file with differences")
            };
            self.refresh();
            return;
        };
        let me = self.clone();
        self.confirm_leave(move || me.load(next, Some(delta)));
    }

    /// Reads both files in the background and shows them. `skip` is the
    /// direction to keep moving in when the contents turn out identical.
    fn load(&self, index: usize, skip: Option<i32>) {
        let inner = &self.inner;
        let (item, locations) = {
            let state = inner.ui.state.borrow();
            let Some(item) = state.items.get(index).cloned() else {
                return;
            };
            let (Some(left), Some(right)) = (&item.left, &item.right) else {
                return;
            };
            let locations = (left.location.clone(), right.location.clone());
            (item, locations)
        };
        inner.index.set(Some(index));
        let generation = inner.generation.get() + 1;
        inner.generation.set(generation);
        inner.note.borrow_mut().clear();
        *inner.model.borrow_mut() = Model::Empty;
        inner.title.set_label(&super::display_path(&item));
        inner.left.path.set_label(&locations.0.to_string());
        inner.right.path.set_label(&locations.1.to_string());
        self.show_message(&gettext("Loading\u{2026}"));
        inner.ui.compare_open.set(true);
        inner.stack.set_visible_child_name("compare");
        self.refresh();
        let registry = inner.registry.clone();
        let me = self.clone();
        glib::spawn_future_local(async move {
            let result =
                gio::spawn_blocking(move || fetch(&registry, &locations.0, &locations.1)).await;
            if me.inner.generation.get() != generation {
                return;
            }
            match result {
                Ok(fetched) => me.loaded(index, fetched, skip),
                Err(_) => me.show_message(&gettext("Loading the files failed.")),
            }
        });
    }

    fn loaded(&self, index: usize, fetched: Fetched, skip: Option<i32>) {
        let inner = &self.inner;
        *inner.infos.borrow_mut() = fetched.infos;
        let (model, identical) = match fetched.loaded {
            Loaded::Failed(error) => {
                // Translators: {error} is the reason.
                self.show_message(
                    &gettext("Cannot read the files: {error}").fill(&[("error", &error)]),
                );
                return;
            }
            Loaded::TooLarge => {
                self.show_message(
                    &gettext("These text files are larger than {size} MiB and are not compared.")
                        .fill(&[("size", &(TEXT_LIMIT / (1024 * 1024)))]),
                );
                return;
            }
            Loaded::Text { left, right } => {
                let model = TextModel::new(&left, &right);
                let identical = model.hunks.is_empty() && left == right;
                (Model::Text(Box::new(model)), identical)
            }
            Loaded::Binary {
                left,
                right,
                truncated,
            } => {
                let model = BinModel::new(left, right, truncated);
                let identical = model.runs.is_empty();
                (Model::Binary(Box::new(model)), identical)
            }
        };
        if identical && let Some(delta) = skip {
            if let Some(next) = self.neighbour(index, delta) {
                self.load(next, skip);
                return;
            }
            *inner.note.borrow_mut() = gettext("no further file with differences");
        }
        let mut model = model;
        if let Model::Binary(bin) = &mut model {
            bin.ascii = inner.buttons.ascii.is_active();
        }
        *inner.model.borrow_mut() = model;
        self.render(true);
        let view = inner.left.view.clone();
        glib::idle_add_local_once(move || {
            view.grab_focus();
        });
    }

    fn show_message(&self, text: &str) {
        let inner = &self.inner;
        *inner.model.borrow_mut() = Model::Message;
        inner.message.set_label(text);
        inner.body.set_visible_child_name("message");
        self.refresh();
    }

    // ---- navigation and editing

    fn step_change(&self, delta: i32) {
        let moved = match &mut *self.inner.model.borrow_mut() {
            Model::Text(text) if !text.hunks.is_empty() => {
                text.current = wrap(text.current, delta, text.hunks.len());
                true
            }
            Model::Binary(bin) if !bin.runs.is_empty() => {
                bin.current = wrap(bin.current, delta, bin.runs.len());
                true
            }
            _ => false,
        };
        if moved {
            self.inner.note.borrow_mut().clear();
            self.mark_current(true);
            self.refresh();
        }
    }

    fn copy_change(&self, direction: Direction) {
        let target = match direction {
            Direction::LeftToRight => 1,
            Direction::RightToLeft => 0,
        };
        if let Some(reason) = self.inner.infos.borrow()[target].read_only {
            if matches!(&*self.inner.model.borrow(), Model::Text(_)) {
                let reason = gettext(reason);
                // Translators: {reason} says why, for example "the file is read-only".
                *self.inner.note.borrow_mut() = if target == 0 {
                    gettext("Left side is read-only: {reason}")
                } else {
                    gettext("Right side is read-only: {reason}")
                }
                .fill(&[("reason", &reason)]);
                self.refresh();
            }
            return;
        }
        {
            let mut model = self.inner.model.borrow_mut();
            let Model::Text(text) = &mut *model else {
                return;
            };
            let Some(hunk) = text.hunks.get(text.current).cloned() else {
                return;
            };
            if text.undo.len() >= UNDO_DEPTH {
                text.undo.remove(0);
            }
            text.undo.push(Undo {
                side: target,
                lines: text.lines[target].clone(),
                was_dirty: text.dirty[target],
                current: text.current,
            });
            let [left, right] = &mut text.lines;
            apply_hunk(left, right, &hunk, direction);
            text.dirty[target] = true;
            text.rediff();
        }
        self.inner.note.borrow_mut().clear();
        self.render(false);
    }

    fn undo(&self) {
        {
            let mut model = self.inner.model.borrow_mut();
            let Model::Text(text) = &mut *model else {
                return;
            };
            let Some(undo) = text.undo.pop() else {
                return;
            };
            text.lines[undo.side] = undo.lines;
            text.dirty[undo.side] = undo.was_dirty;
            text.current = undo.current;
            text.rediff();
        }
        self.inner.note.borrow_mut().clear();
        self.render(false);
    }

    /// Writes the modified sides. Returns whether everything was saved.
    fn save(&self) -> bool {
        let inner = &self.inner;
        let Some(index) = inner.index.get() else {
            return false;
        };
        let item = inner.ui.state.borrow().items.get(index).cloned();
        let Some(item) = item else { return false };
        let sides = [item.left.as_ref(), item.right.as_ref()];
        let mut saved_any = false;
        for side in 0..2 {
            let (content, location) = {
                let model = inner.model.borrow();
                let Model::Text(text) = &*model else {
                    return false;
                };
                if !text.dirty[side] {
                    continue;
                }
                let Some(entry) = sides[side] else {
                    return false;
                };
                (join_lines(&text.lines[side]), entry.location.clone())
            };
            let stamp = inner.infos.borrow()[side].stamp;
            let (Location::Local(path), None) = (&location, inner.infos.borrow()[side].read_only)
            else {
                *inner.note.borrow_mut() = if side == 0 {
                    gettext("Left side cannot be saved")
                } else {
                    gettext("Right side cannot be saved")
                };
                self.refresh();
                return false;
            };
            if let Err(error) = write_atomic(path, content.as_bytes(), stamp) {
                // Translators: {error} is the reason.
                *inner.note.borrow_mut() = if side == 0 {
                    gettext("Saving the Left side failed: {error}")
                } else {
                    gettext("Saving the Right side failed: {error}")
                }
                .fill(&[("error", &error)]);
                self.refresh();
                return false;
            }
            inner.infos.borrow_mut()[side].stamp = file_stamp(path).ok();
            if let Model::Text(text) = &mut *inner.model.borrow_mut() {
                text.dirty[side] = false;
            }
            saved_any = true;
        }
        if !saved_any {
            return true;
        }
        if let Model::Text(text) = &mut *inner.model.borrow_mut() {
            text.undo.clear();
        }
        // Compare the row again so the list shows the new status.
        let options = inner.ui.state.borrow().row_options.clone();
        let mut note = gettext("Saved");
        if let Some(options) = options {
            match lcmd_core::recompare(&inner.registry, &item, &options, &CancelToken::default()) {
                Ok(fresh) => {
                    let status = &super::status_text(fresh.status);
                    super::refresh_row(&inner.ui, index, &fresh);
                    // Translators: {status} is the new comparison status of the row, for example "Same".
                    note = gettext("Saved. The row is now: {status}").fill(&[("status", status)]);
                }
                Err(error) => {
                    // Translators: {error} is the reason.
                    note = gettext("Saved, but the row could not be compared: {error}")
                        .fill(&[("error", &error)]);
                }
            }
        }
        *inner.note.borrow_mut() = note;
        self.render(false);
        true
    }

    // ---- drawing

    /// Redraws the panes from the model. `reset_scroll` scrolls to the first
    /// change (used when a file was just loaded).
    fn render(&self, reset_scroll: bool) {
        let inner = &self.inner;
        {
            let model = inner.model.borrow();
            match &*model {
                Model::Text(text) => self.render_text(text),
                Model::Binary(bin) => self.render_binary(bin),
                Model::Empty | Model::Message => {}
            }
            if matches!(&*model, Model::Text(_) | Model::Binary(_)) {
                inner.body.set_visible_child_name("panes");
            }
        }
        if reset_scroll {
            for pane in [&inner.left, &inner.right] {
                pane.scroll.vadjustment().set_value(0.0);
                pane.scroll.hadjustment().set_value(0.0);
            }
        }
        self.mark_current(true);
        self.refresh();
    }

    fn render_text(&self, text: &TextModel) {
        let inner = &self.inner;
        let panes = [&inner.left, &inner.right];
        let width = text.lines[0]
            .len()
            .max(text.lines[1].len())
            .to_string()
            .len();
        let mut texts = [String::new(), String::new()];
        let mut numbers = [String::new(), String::new()];
        for (position, row) in text.rows.iter().enumerate() {
            for (side, line) in [row.left, row.right].into_iter().enumerate() {
                if position > 0 {
                    texts[side].push('\n');
                    numbers[side].push('\n');
                }
                if let Some(line) = line {
                    texts[side].push_str(&display_line(&text.lines[side][line]));
                    let _ = write!(numbers[side], "{:>width$}", line + 1);
                } else {
                    // GTK does not paint the background of an empty line.
                    texts[side].push(' ');
                    numbers[side].push(' ');
                }
            }
        }
        for (side, pane) in panes.iter().enumerate() {
            // The trailing newline lets an empty last (filler) row be drawn.
            pane.buffer().set_text(&format!("{}\n", texts[side]));
            pane.gutter_buffer()
                .set_text(&format!("{}\n", numbers[side]));
            pane.fit_gutter(width);
            let gutter = pane.gutter_buffer();
            let (start, end) = gutter.bounds();
            gutter.apply_tag_by_name("dim", &start, &end);
        }
        let mut intra = 0;
        for (index, hunk) in text.hunks.iter().enumerate() {
            let rows = &text.hunk_rows[index];
            let kind = hunk.kind();
            for (side, pane) in panes.iter().enumerate() {
                let length = [hunk.left.len(), hunk.right.len()][side];
                let real = rows.start..rows.start + length;
                let tag = match (kind, side) {
                    (HunkKind::LeftOnly, 0) => "left-only",
                    (HunkKind::RightOnly, 1) => "right-only",
                    (HunkKind::Changed, _) => "changed",
                    _ => "",
                };
                for buffer in [pane.buffer(), pane.gutter_buffer()] {
                    if !tag.is_empty() {
                        tag_rows(&buffer, tag, real.clone());
                    }
                    tag_rows(&buffer, "filler", real.end..rows.end);
                }
            }
            if kind == HunkKind::Changed {
                for offset in 0..hunk.left.len().min(hunk.right.len()) {
                    if intra >= INTRA_LINE_CAP {
                        break;
                    }
                    intra += 1;
                    let left = &text.lines[0][hunk.left.start + offset];
                    let right = &text.lines[1][hunk.right.start + offset];
                    if let Some((left_changes, right_changes)) = char_diff(left, right) {
                        let row = rows.start + offset;
                        for range in left_changes {
                            tag_chars(&inner.left.buffer(), "intra-left", row, range);
                        }
                        for range in right_changes {
                            tag_chars(&inner.right.buffer(), "intra-right", row, range);
                        }
                    }
                }
            }
        }
    }

    fn render_binary(&self, bin: &BinModel) {
        let inner = &self.inner;
        let panes = [&inner.left, &inner.right];
        let mut offsets = String::new();
        let mut texts = [String::new(), String::new()];
        for (position, &row) in bin.rows.iter().enumerate() {
            if position > 0 {
                offsets.push('\n');
                texts[0].push('\n');
                texts[1].push('\n');
            }
            let _ = write!(offsets, "{:08x}", row * HEX_WIDTH);
            for side in 0..2 {
                texts[side].push_str(&hex_row(&bin.data[side], row, bin.ascii));
            }
        }
        for (side, pane) in panes.iter().enumerate() {
            pane.buffer().set_text(&format!("{}\n", texts[side]));
            pane.gutter_buffer().set_text(&format!("{offsets}\n"));
            pane.fit_gutter(8);
            let gutter = pane.gutter_buffer();
            let (start, end) = gutter.bounds();
            gutter.apply_tag_by_name("dim", &start, &end);
            for run in &bin.runs {
                tag_run(&pane.buffer(), bin, side, run, "bin-diff");
            }
        }
    }

    /// Marks the current change (and scrolls to it).
    fn mark_current(&self, scroll: bool) {
        let inner = &self.inner;
        let panes = [&inner.left, &inner.right];
        let model = inner.model.borrow();
        let first_row = match &*model {
            Model::Text(text) => {
                for pane in panes {
                    clear_tags(&pane.buffer(), &CURRENT_TAGS);
                    clear_tags(&pane.gutter_buffer(), &CURRENT_TAGS);
                }
                let Some(hunk) = text.hunks.get(text.current) else {
                    return;
                };
                let rows = &text.hunk_rows[text.current];
                for (side, pane) in panes.iter().enumerate() {
                    let length = [hunk.left.len(), hunk.right.len()][side];
                    let tag = match (hunk.kind(), side) {
                        (HunkKind::LeftOnly, 0) => "cur-left-only",
                        (HunkKind::RightOnly, 1) => "cur-right-only",
                        (HunkKind::Changed, _) => "cur-changed",
                        _ => continue,
                    };
                    let real = rows.start..rows.start + length;
                    tag_rows(&pane.buffer(), tag, real.clone());
                    tag_rows(&pane.gutter_buffer(), tag, real);
                }
                rows.start
            }
            Model::Binary(bin) => {
                for pane in panes {
                    clear_tags(&pane.buffer(), &["bin-cur"]);
                }
                let Some(run) = bin.runs.get(bin.current) else {
                    return;
                };
                for (side, pane) in panes.iter().enumerate() {
                    tag_run(&pane.buffer(), bin, side, run, "bin-cur");
                }
                bin.rows
                    .binary_search(&(run.start / HEX_WIDTH))
                    .unwrap_or(0)
            }
            _ => return,
        };
        drop(model);
        if scroll {
            let buffer = inner.left.buffer();
            let iter = line_iter(&buffer, first_row);
            let mark = buffer
                .mark("current-change")
                .unwrap_or_else(|| buffer.create_mark(Some("current-change"), &iter, true));
            buffer.move_mark(&mark, &iter);
            inner.left.view.scroll_to_mark(&mark, 0.1, true, 0.0, 0.3);
        }
    }

    /// Button states and the status line.
    fn refresh(&self) {
        // Edits, undo and saving all end here.
        crate::window::logout::changed();
        let inner = &self.inner;
        let buttons = &inner.buttons;
        let index = inner.index.get();
        let prev = index.and_then(|index| self.neighbour(index, -1)).is_some();
        let next = index.and_then(|index| self.neighbour(index, 1)).is_some();
        buttons.prev_file.set_sensitive(prev);
        buttons.next_file.set_sensitive(next);
        let infos = inner.infos.borrow();
        let model = inner.model.borrow();
        let text = matches!(&*model, Model::Text(_));
        for button in [
            &buttons.copy_right,
            &buttons.copy_left,
            &buttons.undo,
            &buttons.save,
        ] {
            button.set_visible(text);
        }
        buttons
            .ascii
            .set_visible(matches!(&*model, Model::Binary(_)));
        let changes = match &*model {
            Model::Text(text) => text.hunks.len(),
            Model::Binary(bin) => bin.runs.len(),
            _ => 0,
        };
        buttons.prev_change.set_sensitive(changes > 0);
        buttons.next_change.set_sensitive(changes > 0);
        let mut parts: Vec<String> = Vec::new();
        match &*model {
            Model::Text(text) => {
                for (button, target) in [(&buttons.copy_right, 1), (&buttons.copy_left, 0)] {
                    let reason = infos[target].read_only;
                    button.set_sensitive(changes > 0 && reason.is_none());
                    button.set_tooltip_text(Some(&match reason {
                        Some(reason) => {
                            let reason = gettext(reason);
                            // Translators: {reason} says why, for example "the file is read-only".
                            if target == 0 {
                                gettext("The left side is read-only: {reason}")
                            } else {
                                gettext("The right side is read-only: {reason}")
                            }
                            .fill(&[("reason", &reason)])
                        }
                        None if target == 1 => {
                            gettext("Copy this change from left to right (Alt+Right)")
                        }
                        None => gettext("Copy this change from right to left (Alt+Left)"),
                    }));
                }
                buttons.undo.set_sensitive(!text.undo.is_empty());
                buttons.save.set_sensitive(text.dirty != [false; 2]);
                if changes > 0 {
                    // Translators: position among the changes of a file; {current} and {total} are numbers.
                    parts.push(
                        gettext("Change {current} of {total}")
                            .fill(&[("current", &(text.current + 1)), ("total", &changes)]),
                    );
                } else if text.bytes_equal() {
                    parts.push(gettext("The files are identical"));
                } else {
                    parts.push(gettext(
                        "No line differences (line endings or the final newline differ)",
                    ));
                }
                match text.dirty {
                    [true, true] => parts.push(gettext("both sides modified")),
                    [true, false] => parts.push(gettext("left modified")),
                    [false, true] => parts.push(gettext("right modified")),
                    [false, false] => {}
                }
                for (side, info) in infos.iter().enumerate() {
                    if let Some(reason) = info.read_only {
                        let reason = gettext(reason);
                        // Translators: {reason} says why, for example "the file is read-only".
                        parts.push(
                            if side == 0 {
                                gettext("left is read-only ({reason})")
                            } else {
                                gettext("right is read-only ({reason})")
                            }
                            .fill(&[("reason", &reason)]),
                        );
                    }
                }
            }
            Model::Binary(bin) => {
                parts.push(if changes > 0 {
                    // Translators: position among the differences of a binary file;
                    // {current} and {total} are numbers.
                    gettext("Binary files, difference {current} of {total}")
                        .fill(&[("current", &(bin.current + 1)), ("total", &changes)])
                } else {
                    gettext("Binary files are identical")
                });
                parts.push(
                    lcmd_core::plural::plural_len(
                        bin.data[1].len(),
                        "{left} / 1 byte, read-only",
                        "{left} / {n} bytes, read-only",
                    )
                    .replace("{left}", &bin.data[0].len().to_string()),
                );
                parts.extend(bin.notes.iter().cloned());
            }
            Model::Message | Model::Empty => {}
        }
        let note = inner.note.borrow();
        if !note.is_empty() {
            parts.push(note.clone());
        }
        inner.status.set_label(&parts.join(" \u{b7} "));
        inner.status.set_tooltip_text(Some(&parts.join("\n")));
    }
}

fn wrap(current: usize, delta: i32, count: usize) -> usize {
    ((current as i64 + i64::from(delta)).rem_euclid(count as i64)) as usize
}

/// One hex row of a file: hex bytes and the ASCII column, or ASCII only.
fn hex_row(data: &[u8], row: usize, ascii_only: bool) -> String {
    let base = row * HEX_WIDTH;
    let mut text = String::new();
    if !ascii_only {
        for index in 0..HEX_WIDTH {
            match data.get(base + index) {
                Some(byte) => {
                    let _ = write!(text, "{byte:02x} ");
                }
                None => text.push_str("   "),
            }
        }
        text.push('|');
    }
    for index in 0..HEX_WIDTH {
        text.push(match data.get(base + index) {
            Some(&byte) if (0x20..0x7f).contains(&byte) => char::from(byte),
            Some(_) => '.',
            None => ' ',
        });
    }
    if !ascii_only {
        text.push('|');
    }
    text
}

/// Character columns of byte `index` of a row: its hex digits (hex mode only)
/// and its ASCII character.
fn byte_columns(index: usize, ascii_only: bool) -> (Option<Range<usize>>, usize) {
    if ascii_only {
        (None, index)
    } else {
        let hex = index * 3;
        (Some(hex..hex + 2), 3 * HEX_WIDTH + 1 + index)
    }
}

/// Tags the bytes of `run` that exist on `side` in the displayed rows.
fn tag_run(buffer: &gtk::TextBuffer, bin: &BinModel, side: usize, run: &Range<usize>, tag: &str) {
    let length = bin.data[side].len();
    let end = run.end.min(length);
    if run.start >= end {
        return;
    }
    for row in run.start / HEX_WIDTH..=(end - 1) / HEX_WIDTH {
        let Ok(line) = bin.rows.binary_search(&row) else {
            continue;
        };
        let base = row * HEX_WIDTH;
        let first = run.start.max(base) - base;
        let last = end.min(base + HEX_WIDTH) - base - 1;
        let (first_hex, first_ascii) = byte_columns(first, bin.ascii);
        let (last_hex, last_ascii) = byte_columns(last, bin.ascii);
        if let (Some(first_hex), Some(last_hex)) = (first_hex, last_hex) {
            tag_chars(buffer, tag, line, first_hex.start..last_hex.end);
        }
        tag_chars(buffer, tag, line, first_ascii..last_ascii + 1);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::assert_is_empty, clippy::single_range_in_vec_init)]
    use super::*;

    #[test]
    fn hex_rows_and_columns_line_up() {
        let row = hex_row(b"AB\x00z", 0, false);
        assert_eq!(row, "41 42 00 7a             |AB.z    |");
        assert_eq!(row.chars().count(), 3 * HEX_WIDTH + 1 + HEX_WIDTH + 1);
        assert_eq!(hex_row(b"AB\x00z", 0, true), "AB.z    ");
        // The ASCII column of byte 2 is where its character really is.
        let (hex, ascii) = byte_columns(2, false);
        assert_eq!(hex, Some(6..8));
        assert_eq!(row.chars().nth(ascii), Some('.'));
        let (hex, ascii) = byte_columns(7, false);
        assert_eq!(hex, Some(21..23));
        let long: Vec<u8> = (0..8).collect();
        let row = hex_row(&long, 0, false);
        assert_eq!(&row[21..23], "07");
        assert_eq!(row.chars().nth(ascii), Some('.'));
        assert_eq!(byte_columns(5, true), (None, 5));
        assert_eq!(hex_row(b"abc", 1, false).trim(), "|        |");
    }

    #[test]
    fn binary_model_lists_only_differing_rows() {
        let left = vec![0u8; 100];
        let mut right = left.clone();
        right[3] = 1;
        right[4] = 1;
        right[70] = 9;
        let bin = BinModel::new(left, right, false);
        assert_eq!(bin.runs, [3..5, 70..71]);
        assert_eq!(bin.rows, [0, 8]);
        assert!(bin.notes.is_empty());
        // A longer file: the tail differs.
        let bin = BinModel::new(
            vec![1, 2],
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17],
            true,
        );
        assert_eq!(bin.runs, [2..17]);
        assert_eq!(bin.rows, [0, 1, 2]);
        assert_eq!(bin.notes.len(), 1);
    }

    #[test]
    fn binary_model_caps_the_rows() {
        let left = vec![0u8; HEX_ROW_CAP * HEX_WIDTH * 2];
        let right = vec![1u8; HEX_ROW_CAP * HEX_WIDTH * 2];
        let bin = BinModel::new(left, right, false);
        assert_eq!(bin.rows.len(), HEX_ROW_CAP);
        assert_eq!(bin.runs.len(), 1);
        assert_eq!(bin.runs[0].end, HEX_ROW_CAP * HEX_WIDTH);
        assert!(bin.notes.iter().any(|note| note.contains("differing rows")));
    }

    #[test]
    fn text_model_tracks_hunk_rows_and_clamps_the_current_change() {
        let mut model = TextModel::new("a\nb\nc\nd\n", "a\nX\nc\nY\nZ\n");
        assert_eq!(model.hunks.len(), 2);
        assert_eq!(model.hunk_rows, [1..2, 3..5]);
        model.current = 1;
        let [left, right] = &mut model.lines;
        let hunk = model.hunks[1].clone();
        apply_hunk(left, right, &hunk, Direction::LeftToRight);
        model.rediff();
        assert_eq!(model.hunks.len(), 1);
        assert_eq!(model.current, 0);
        assert!(!model.bytes_equal());
    }

    #[test]
    fn display_lines_never_contain_line_breaks() {
        assert_eq!(display_line("a\r\n"), "a");
        assert_eq!(display_line("a\rb\n"), "a\u{240d}b");
        assert!(!display_line("x\u{2029}y").contains('\u{2029}'));
        assert_eq!(wrap(0, -1, 3), 2);
        assert_eq!(wrap(2, 1, 3), 0);
    }
}
