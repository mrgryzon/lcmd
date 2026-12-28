//! What the viewer says to a screen reader.
//!
//! The content is a scrolled list of labels (text) or a text view without a
//! caret (hex), and the keys scroll it: nothing a screen reader follows by
//! itself. So the viewer announces the line: the first one of a file that
//! opens, the one a key brought to the top, the match of a search. Where a key
//! cannot scroll (a short file, the last page) it goes through the lines shown
//! instead, without moving anything, so that every line can be heard.
//!
//! An announcement waits until the keys pause and the lines are loaded (the
//! viewer's own poll timer looks, there is no timer or tick of its own), so a
//! held key says only where it stops. GTK does not tell whether anybody
//! listens; the cost without a listener is reading the rows shown once.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;

use super::controls::ScrollKey;
use super::formatted::mode_file;
use super::loading::split_row;
use super::{CONTINUATION, Inner, ViewerMode};
use crate::i18n::{Fill, gettext};

/// How long the keys must pause, and the content must have settled.
const SETTLE: Duration = Duration::from_millis(250);
/// Longest part of a row that is said, in characters.
const MAX_CHARS: usize = 500;

/// What is waiting to be said.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Say {
    /// The file that opened and its first shown line.
    Open,
    /// The line a scroll key reached: its text alone for Up and Down.
    Key { numbered: bool },
    /// The line a jump reached (another view, Go to), with its number.
    Jump,
    /// The line of a search match, and whether the search went round the file
    /// to find it (`Some(true)`: backwards, from the end).
    Match(Option<bool>),
}

/// Where the view is: the first loaded line and the scroll value of the text,
/// or the first byte of the hex view.
type Place = (u64, u64);

#[derive(Default)]
pub(super) struct Speech {
    pending: Cell<Option<(Say, Instant)>>,
    /// Where the view was before the keys that wait to be answered.
    before: Cell<Place>,
    /// The row said last while the view could not move, and where that was.
    cursor: Cell<(Place, usize)>,
    /// Rows the waiting keys go down (negative: up) if the view cannot move.
    steps: Cell<i64>,
}

/// A row on screen: the number of its line (text views) and its text.
struct Row {
    line: Option<u64>,
    text: String,
}

fn queue(inner: &Inner, say: Say) {
    inner
        .speech
        .pending
        .set(Some((say, Instant::now() + SETTLE)));
}

/// The full viewer has opened a file: say it (Quick View says nothing).
pub(super) fn opened(inner: &Inner) {
    if inner.full {
        queue(inner, Say::Open);
    }
}

/// The user went somewhere else: another view or encoding, or Go to.
pub(super) fn jumped(inner: &Inner) {
    queue(inner, Say::Jump);
}

/// A search found a match: say its line once it is shown.
pub(super) fn matched(inner: &Inner, wrapped: Option<bool>) {
    queue(inner, Say::Match(wrapped));
}

/// Says the status line now: a search that found nothing or could not run.
pub(super) fn status(inner: &Inner) {
    inner.speech.pending.set(None);
    speak(inner, &inner.status.text());
}

/// Announces through the window: GTK drops an announcement of a widget that no
/// assistive technology has looked at yet, such as the list of lines.
fn speak(inner: &Inner, text: &str) {
    if let Some(window) = inner.stack.root().and_downcast::<gtk::Window>() {
        crate::a11y::announce(&window, text);
    }
}

/// A scroll key is about to be handled.
pub(super) fn key(inner: &Rc<Inner>, kind: ScrollKey) {
    let speech = &inner.speech;
    let (steps, numbered) = match kind {
        ScrollKey::LineUp => (-1, false),
        ScrollKey::LineDown => (1, false),
        ScrollKey::PageUp => (-page(inner), true),
        ScrollKey::PageDown => (page(inner), true),
        ScrollKey::Start => (i64::from(i32::MIN), true),
        ScrollKey::End => (i64::from(i32::MAX), true),
        // Sideways: the same lines stay.
        ScrollKey::Left | ScrollKey::Right | ScrollKey::RowStart | ScrollKey::RowEnd => return,
    };
    // A file that is still opening says its first line.
    if matches!(speech.pending.get(), Some((Say::Open, _))) {
        return;
    }
    // Keys that follow each other are answered once, from where they began.
    if !matches!(speech.pending.get(), Some((Say::Key { .. }, _))) {
        speech.before.set(place(inner));
        speech.steps.set(0);
    }
    speech.steps.set(speech.steps.get().saturating_add(steps));
    queue(inner, Say::Key { numbered });
}

/// Called by the viewer's poll timer.
#[allow(clippy::too_many_lines)] // One match over the things to say.
pub(super) fn poll(inner: &Rc<Inner>) {
    let speech = &inner.speech;
    let Some((say, due)) = speech.pending.get() else {
        return;
    };
    let hex = inner.mode.get() == ViewerMode::Hex;
    if !hex && !super::plugin::shows_text(inner) {
        // A picture or the metadata has no lines: the focus says what it is.
        // A view that is still loading is waited for.
        if inner.file.borrow().is_some() && !inner.busy.get() {
            speech.pending.set(None);
        }
        return;
    }
    let file = mode_file(inner);
    let loading = inner.busy.get()
        || inner.requested_line.get().is_some()
        || inner.pending_offset.get().is_some()
        || inner.text_end_pending.get()
        || file
            .as_ref()
            .is_none_or(|file| !hex && inner.store.n_items() == 0 && !file.is_empty());
    if loading || !inner.stack.is_mapped() {
        speech.pending.set(Some((say, Instant::now() + SETTLE)));
        return;
    }
    if Instant::now() < due {
        return;
    }
    let rows = if hex {
        hex_rows(inner)
    } else {
        text_rows(inner)
    };
    if rows.is_empty() && file.is_some_and(|file| !file.is_empty()) {
        // Loaded but not laid out yet.
        speech.pending.set(Some((say, Instant::now() + SETTLE)));
        return;
    }
    speech.pending.set(None);
    let here = place(inner);
    let text = match say {
        Say::Open => {
            speech.cursor.set((here, 0));
            let name = inner
                .name
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
            Some(match rows.first() {
                // Translators: said by a screen reader when the viewer opens;
                // {name} is the file and {text} its first shown line.
                Some(row) => gettext("{name}: {text}")
                    .fill(&[("name", &name), ("text", &spoken(row, false))]),
                // Translators: said by a screen reader; {name} is the file.
                None => gettext("{name}: empty file").fill(&[("name", &name)]),
            })
        }
        Say::Jump => {
            speech.cursor.set((here, 0));
            rows.first().map(|row| spoken(row, true))
        }
        Say::Match(wrapped) => {
            speech.cursor.set((here, 0));
            let line = match inner.highlight.get().filter(|_| !hex) {
                Some((index, ..)) => inner.store.string(index).map(|row| {
                    let (prefix, body) = split_row(&row);
                    let line = prefix.trim_start_matches(CONTINUATION).trim().parse().ok();
                    spoken(
                        &Row {
                            line,
                            text: body.to_owned(),
                        },
                        true,
                    )
                }),
                None => rows.first().map(|row| spoken(row, true)),
            };
            line.map(|line| match wrapped {
                // Translators: said by a screen reader; {text} is the line of
                // the match.
                Some(false) => {
                    gettext("Search continued from the top. {text}").fill(&[("text", &line)])
                }
                // Translators: said by a screen reader; {text} is the line of
                // the match.
                Some(true) => {
                    gettext("Search continued from the end. {text}").fill(&[("text", &line)])
                }
                None => line,
            })
        }
        Say::Key { numbered } => {
            let before = speech.before.get();
            if here == before {
                // The view could not move: go through the lines it shows.
                let (at, row) = speech.cursor.get();
                let from = if at == here { row } else { 0 };
                let last = rows.len().saturating_sub(1);
                let to = i64::try_from(from)
                    .unwrap_or(0)
                    .saturating_add(speech.steps.get())
                    .max(0);
                let to = usize::try_from(to).unwrap_or(0).min(last);
                speech.cursor.set((here, to));
                (to != from)
                    .then(|| rows.get(to).map(|row| spoken(row, numbered)))
                    .flatten()
            } else {
                speech.cursor.set((here, 0));
                rows.first().map(|row| spoken(row, numbered))
            }
        }
    };
    if let Some(text) = text {
        speak(inner, &text);
    }
    // What a compressed file lacks is heard when it opens.
    if say == Say::Open && super::unpacked::incomplete(inner) {
        speak(inner, &inner.status.text());
    }
}

fn spoken(row: &Row, numbered: bool) -> String {
    let mut text: String = row.text.chars().take(MAX_CHARS).collect();
    if text.len() < row.text.len() {
        text.push('…');
    }
    if text.trim().is_empty() {
        // Translators: said by a screen reader for an empty line.
        text = gettext("Blank");
    }
    match row.line.filter(|_| numbered) {
        // Translators: said by a screen reader; {n} is the number of a line of
        // the viewed file and {text} the line.
        Some(line) => gettext("Line {n}: {text}").fill(&[("n", &line), ("text", &text)]),
        None => text,
    }
}

fn place(inner: &Inner) -> Place {
    if inner.mode.get() == ViewerMode::Hex {
        (inner.hex_top.get(), 0)
    } else {
        (
            inner.first_line.get(),
            inner.text_view.vadjustment().value().to_bits(),
        )
    }
}

/// Rows a page key goes over.
fn page(inner: &Rc<Inner>) -> i64 {
    let rows = if inner.mode.get() == ViewerMode::Hex {
        usize::try_from(inner.hex_rows.get()).unwrap_or(1)
    } else {
        text_rows(inner).len()
    };
    i64::try_from(rows.saturating_sub(1).max(1)).unwrap_or(1)
}

/// The rows of the text view that are on screen, from the top: those whose
/// middle is in the view (a sliver of a row is not the line shown first).
fn text_rows(inner: &Inner) -> Vec<Row> {
    #[allow(clippy::cast_precision_loss)]
    let height = inner.text_view.height() as f32;
    let mut rows: Vec<(f32, Row)> = Vec::new();
    let mut child = inner.list.first_child();
    while let Some(item) = child {
        child = item.next_sibling();
        if !item.is_mapped() {
            continue;
        }
        let Some(content) = item.first_child() else {
            continue;
        };
        let (Some(number), Some(label)) = (
            content.first_child().and_downcast::<gtk::Label>(),
            content.last_child().and_downcast::<gtk::Label>(),
        ) else {
            continue;
        };
        let Some(bounds) = item.compute_bounds(&inner.text_view) else {
            continue;
        };
        let middle = bounds.y() + bounds.height() / 2.0;
        // A row taller than the view counts while it covers the top.
        let covers_top = bounds.y() <= 1.0 && bounds.y() + bounds.height() >= height;
        if !(covers_top || (middle >= 0.0 && middle <= height)) {
            continue;
        }
        let line = number
            .widget_name()
            .strip_prefix("viewer-line-")
            .and_then(|digits| digits.parse().ok());
        rows.push((
            bounds.y(),
            Row {
                line,
                text: label.text().into(),
            },
        ));
    }
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.into_iter().map(|(_, row)| row).collect()
}

/// A row of the hex view with its offset without the leading zeros, which
/// would be read one by one.
fn hex_row(row: &str) -> String {
    match row.split_once("  ") {
        Some((offset, rest)) => match u64::from_str_radix(offset, 16) {
            Ok(offset) => format!("0x{offset:X}: {rest}"),
            Err(_) => row.to_owned(),
        },
        None => row.to_owned(),
    }
}

/// The rows of the hex view (it holds only those that fit).
fn hex_rows(inner: &Inner) -> Vec<Row> {
    let buffer = inner.hex_view.buffer();
    let (start, end) = buffer.bounds();
    buffer
        .text(&start, &end, false)
        .lines()
        .map(|line| Row {
            line: None,
            text: hex_row(line),
        })
        .collect()
}
