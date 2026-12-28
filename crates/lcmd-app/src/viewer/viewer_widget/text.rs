use std::io::{self};
use std::rc::Rc;
use std::thread;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::CancelToken;
use lcmd_core::viewer::ansi::strip_sgr;
use lcmd_core::viewer::search::Needle;
use lcmd_core::viewer::syntax::{Span, spans_in_row};
use lcmd_core::viewer::{
    ViewerFile, ViewerLine, WRAP_CHUNK_BYTES, WRAP_PAGE_BYTES, volume_window, wrap_chunks,
};

use super::formatted::{self, mode_file};
use super::{
    CONTINUATION, Event, Inner, LinesPage, NUMBER_WIDTH, PAGE_LINES, Position, Target, ViewerMode,
    WRAPPED_PAGE_LINES, hex_goto,
};
use crate::i18n::{Fill, gettext, ngettext};

/// Makes decoded file text safe for GTK strings: NUL bytes (common in binary
/// files) cannot be passed to GTK and are shown as the visible symbol U+2400.
pub(super) fn printable(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains('\0') {
        std::borrow::Cow::Owned(text.replace('\0', "\u{2400}"))
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

/// The text of a line as shown: printable, with the truncation note.
pub(super) fn display_text(line: &ViewerLine) -> String {
    if line.truncated {
        // Translators: a very long line of a file is cut; {text} is the start of the line.
        gettext("{text} [line truncated]").fill(&[("text", &printable(&line.text))])
    } else {
        printable(&line.text).into_owned()
    }
}

/// The byte ranges of a line's text shown as separate rows.
#[allow(clippy::single_range_in_vec_init)] // One row spanning the whole text.
pub(super) fn row_ranges(text: &str, wrap: bool) -> Vec<std::ops::Range<usize>> {
    if wrap {
        wrap_chunks(text, WRAP_CHUNK_BYTES)
    } else {
        vec![0..text.len()]
    }
}

/// The rows of a page of lines: their texts, the syntax spans of each row (in
/// the row's own text) and the number of rows of the last line.
pub(super) struct FormattedRows {
    pub(super) strings: Vec<String>,
    pub(super) spans: Vec<Vec<Span>>,
    /// The line of each row and the byte of its text the row starts at.
    pub(super) places: Vec<(u64, usize)>,
    pub(super) last_line_rows: u32,
}

/// The rows of `lines`. A row is the line number and two spaces, then the
/// text. Wrapped, a long line is split into rows of at most `WRAP_CHUNK_BYTES`
/// (keeping Pango's layout fast); the later rows start with [`CONTINUATION`]
/// before the number. A row's spans are those of its line cut to the row.
pub(super) fn format_lines(lines: &[ViewerLine], wrap: bool) -> FormattedRows {
    let mut strings = Vec::with_capacity(lines.len());
    let mut spans = Vec::with_capacity(lines.len());
    let mut places = Vec::with_capacity(lines.len());
    let mut last_line_rows = 0;
    for line in lines {
        let text = display_text(line);
        let line_spans = super::syntax::display_spans(line);
        let ranges = row_ranges(&text, wrap);
        last_line_rows = u32::try_from(ranges.len()).unwrap_or(u32::MAX);
        for (index, range) in ranges.into_iter().enumerate() {
            let number = line.number + 1;
            spans.push(spans_in_row(&line_spans, range.clone()));
            places.push((line.number, range.start));
            strings.push(if index == 0 {
                format!("{number:>NUMBER_WIDTH$}  {}", &text[range])
            } else {
                format!("{CONTINUATION}{number:>NUMBER_WIDTH$}  {}", &text[range])
            });
        }
    }
    FormattedRows {
        strings,
        spans,
        places,
        last_line_rows,
    }
}

/// Adds rows at the end of the text store.
pub(super) fn rows_append(inner: &Inner, rows: &FormattedRows) {
    inner
        .row_spans
        .borrow_mut()
        .extend(rows.spans.iter().cloned().map(Rc::from));
    inner.row_places.borrow_mut().extend(&rows.places);
    inner.store.splice(
        inner.store.n_items(),
        0,
        &rows.strings.iter().map(String::as_str).collect::<Vec<_>>(),
    );
}

/// Adds rows at the start of the text store.
pub(super) fn rows_prepend(inner: &Inner, rows: &FormattedRows) {
    {
        let mut spans = inner.row_spans.borrow_mut();
        for row in rows.spans.iter().rev() {
            spans.push_front(Rc::from(row.clone()));
        }
        let mut places = inner.row_places.borrow_mut();
        for place in rows.places.iter().rev() {
            places.push_front(*place);
        }
    }
    inner.store.splice(
        0,
        0,
        &rows.strings.iter().map(String::as_str).collect::<Vec<_>>(),
    );
}

/// Removes `count` rows from the start of the text store.
pub(super) fn rows_remove_front(inner: &Inner, count: u32) {
    {
        let mut spans = inner.row_spans.borrow_mut();
        let count = (count as usize).min(spans.len());
        spans.drain(..count);
        let mut places = inner.row_places.borrow_mut();
        let count = count.min(places.len());
        places.drain(..count);
    }
    inner.store.splice(0, count, &[]);
}

/// Removes `count` rows from the end of the text store.
pub(super) fn rows_remove_back(inner: &Inner, count: u32) {
    let keep = inner.store.n_items().saturating_sub(count);
    inner.row_spans.borrow_mut().truncate(keep as usize);
    inner.row_places.borrow_mut().truncate(keep as usize);
    inner.store.splice(keep, count, &[]);
}

/// Empties the text store (the window of loaded lines).
pub(super) fn clear_rows(inner: &Inner) {
    inner.row_spans.borrow_mut().clear();
    inner.row_places.borrow_mut().clear();
    inner.store.splice(0, inner.store.n_items(), &[]);
    inner.pages.borrow_mut().clear();
    inner.merge_next.set(false);
}

/// Removes the last loaded line (it was only partly indexed) so it can be
/// read again; false when nothing is loaded.
pub(super) fn drop_last_line(inner: &Inner) -> bool {
    let mut pages = inner.pages.borrow_mut();
    let Some(last) = pages.back_mut() else {
        return false;
    };
    let rows = last.last_line_rows.min(last.rows).max(1);
    rows_remove_back(inner, rows);
    last.rows -= rows.min(last.rows);
    last.lines = last.lines.saturating_sub(1);
    if last.lines == 0 {
        pages.pop_back();
    }
    inner.merge_next.set(!pages.is_empty());
    inner.next_line.set(inner.next_line.get().saturating_sub(1));
    true
}

/// Where the byte `offset` (a search match of `length` bytes, or a position
/// for `length` 0) lies in the rows of `line`: the row and, for a match, its
/// start and end byte in that row's text.
pub(super) fn locate_target(
    file: &ViewerFile,
    line: &ViewerLine,
    (offset, length): (u64, usize),
    wrap: bool,
    cancel: &CancelToken,
) -> io::Result<Option<Target>> {
    let Some(before) = offset
        .checked_sub(line.offset)
        .and_then(|before| usize::try_from(before).ok())
        .filter(|before| *before <= 64 * 1024)
    else {
        return Ok(None);
    };
    let prefix = file.read_bytes(line.offset, before, cancel)?;
    let (mut decoded, _) = file.encoding().decode_without_bom_handling(&prefix);
    if file.hides_sgr() {
        decoded = strip_sgr(&decoded, true).0.into_owned().into();
    }
    let start = printable(&decoded).len();
    let text = display_text(line);
    let end = start.saturating_add(length);
    if start > text.len() || (length > 0 && end > printable(&line.text).len()) {
        return Ok(None);
    }
    let ranges = row_ranges(&text, wrap);
    let row = ranges
        .iter()
        .position(|range| start < range.end)
        .unwrap_or(ranges.len() - 1);
    let range = &ranges[row];
    let (Ok(from), Ok(to), Ok(row)) = (
        u32::try_from(start.saturating_sub(range.start)),
        u32::try_from(end.min(range.end).saturating_sub(range.start)),
        u32::try_from(row),
    ) else {
        return Ok(None);
    };
    Ok(Some(Target {
        row,
        range: (length > 0).then_some((from, to)),
    }))
}

/// Lines read per request.
pub(super) fn page_lines(inner: &Inner) -> u32 {
    if inner.wrap.get() {
        WRAPPED_PAGE_LINES
    } else {
        PAGE_LINES
    }
}

/// Pages kept loaded before the far end is dropped.
pub(super) fn window_pages(inner: &Inner) -> u32 {
    if inner.wrap.get() { 3 } else { 10 }
}

pub(super) fn update_lines_status(inner: &Rc<Inner>) {
    if inner.position.get() != Position::Released || super::plugin::lines_status(inner) {
        return;
    }
    if let Some(file) = mode_file(inner) {
        let progress = file.progress();
        if inner.mode.get() == ViewerMode::Formatted
            && let Some(text) = formatted::status_text(inner, progress.line_count)
        {
            inner.status.set_text(&text);
            return;
        }
        // Translators: viewer status; {path} is the viewed file.
        let text = if progress.complete {
            ngettext("{path} — 1 line", "{path} — {n} lines", progress.line_count)
        } else {
            ngettext(
                "{path} — 1 line (indexing)",
                "{path} — {n} lines (indexing)",
                progress.line_count,
            )
        };
        inner
            .status
            .set_text(&text.fill(&[("path", &super::modes::shown_name(inner))]));
    }
}

/// Loads the page of lines just above the loaded window (scrolling up).
pub(super) fn request_lines_before(inner: &Rc<Inner>) {
    let Some(file) = mode_file(inner) else {
        return;
    };
    let first = inner.first_line.get();
    if first == 0 {
        return;
    }
    let start = first.saturating_sub(u64::from(page_lines(inner)));
    let count = usize::try_from(first - start).unwrap_or(0);
    let (cancel, generation) = replace_operation_cancel(inner);
    inner.requested_line.set(Some(start));
    let sender = inner.sender.clone();
    let wrap = inner.wrap.get();
    let spans = super::plugin::spans(inner);
    if let Err(error) = thread::Builder::new()
        .name("viewer-lines-before".into())
        .spawn(move || {
            let result = file
                .read_lines(start, count, &cancel)
                .map(|mut lines| {
                    // Wrapped: only the text volume nearest to the window.
                    let skip = if wrap {
                        volume_window(&lines, WRAP_PAGE_BYTES, true).start
                    } else {
                        0
                    };
                    lines.drain(..skip);
                    super::plugin::colour(&mut lines, spans.as_deref());
                    LinesPage {
                        start: start + skip as u64,
                        requested: start,
                        indexed_bytes: 0,
                        lines,
                        target: None,
                    }
                })
                .map_err(|error| error.to_string());
            let _ = sender.send((generation, Event::LinesBefore(result)));
        })
    {
        inner.requested_line.set(None);
        inner.busy.set(false);
        inner
            .status
            // Translators: {error} is the reason the operation could not start.
            .set_text(&gettext("Cannot start line reader: {error}").fill(&[("error", &error)]));
    }
}

/// After a jump to the end, the loaded window is laid out asynchronously;
/// scroll to its bottom a moment later.
pub(super) fn scroll_text_to_end_later(inner: &Rc<Inner>) {
    let weak = Rc::downgrade(inner);
    glib::timeout_add_local_once(Duration::from_millis(80), move || {
        if let Some(inner) = weak.upgrade() {
            let adjustment = inner.text_view.vadjustment();
            adjustment.set_value(adjustment.upper() - adjustment.page_size());
        }
    });
}

/// Reads a page of lines from `start`. Wrapped, the page holds only
/// `WRAP_PAGE_BYTES` of text (long lines take a page of their own); with
/// `tail` it ends at the last line read instead of starting at the first.
pub(super) fn request_lines(inner: &Rc<Inner>, start: u64, tail: bool) {
    let Some(file) = mode_file(inner) else {
        return;
    };
    if inner.requested_line.get() == Some(start) {
        return;
    }
    let (cancel, generation) = replace_operation_cancel(inner);
    inner.requested_line.set(Some(start));
    let sender = inner.sender.clone();
    let page = page_lines(inner) as usize;
    let wrap = inner.wrap.get();
    let at_window_start = start == inner.first_line.get();
    let spans = super::plugin::spans(inner);
    // A search match (or the offset jumped to) is shown in its row.
    let target = if at_window_start {
        inner
            .last_match
            .borrow()
            .clone()
            .filter(|(_, mode, _)| mode.is_text() || matches!(mode, ViewerMode::Plugin(_)))
            .map(|(query, _, offset)| (offset, query.len()))
            .or_else(|| wrap.then(|| (inner.current_offset.get(), 0)))
    } else {
        None
    };
    if let Err(error) = thread::Builder::new()
        .name("viewer-lines".into())
        .spawn(move || {
            let indexed_bytes = file.progress().indexed_bytes;
            let result = file
                .read_lines(start, page, &cancel)
                .and_then(|mut lines| {
                    let mut first = start;
                    if wrap {
                        let window = volume_window(&lines, WRAP_PAGE_BYTES, tail);
                        lines.truncate(window.end);
                        lines.drain(..window.start);
                        first += window.start as u64;
                    }
                    super::plugin::colour(&mut lines, spans.as_deref());
                    let target = match (lines.first(), target) {
                        (Some(line), Some(target)) if first == start => {
                            locate_target(&file, line, target, wrap, &cancel)?
                        }
                        _ => None,
                    };
                    Ok(LinesPage {
                        start: first,
                        requested: start,
                        indexed_bytes,
                        lines,
                        target,
                    })
                })
                .map_err(|error| error.to_string());
            let _ = sender.send((generation, Event::Lines(result)));
        })
    {
        inner.requested_line.set(None);
        inner.busy.set(false);
        inner
            .status
            // Translators: {error} is the reason the operation could not start.
            .set_text(&gettext("Cannot start line reader: {error}").fill(&[("error", &error)]));
    }
}

#[allow(clippy::too_many_lines)] // One function: validation, then the worker.
pub(super) fn perform_search(inner: &Rc<Inner>, backwards: bool) {
    // A rendered document is searched in its text.
    if !inner.search.text().is_empty() {
        super::preview::to_text(inner);
    }
    inner.position.set(Position::Released);
    let query = inner.search.text().to_string();
    if query.is_empty() {
        inner
            .status
            .set_text(&gettext("Enter text or hexadecimal bytes to search"));
        super::speech::status(inner);
        return;
    }
    if matches!(inner.mode.get(), ViewerMode::Preview | ViewerMode::Metadata)
        || (matches!(inner.mode.get(), ViewerMode::Plugin(_)) && !super::plugin::shows_text(inner))
    {
        inner
            .status
            .set_text(&gettext("Switch to text or hex to search"));
        super::speech::status(inner);
        return;
    }
    let Some(file) = mode_file(inner) else {
        inner.status.set_text(&gettext("File is still loading"));
        return;
    };
    let hex_mode = inner.mode.get() == ViewerMode::Hex;
    let pattern = if hex_mode {
        match parse_hex(&query) {
            Ok(pattern) => Some(pattern),
            Err(error) => {
                inner.status.set_text(&error);
                super::speech::status(inner);
                return;
            }
        }
    } else {
        None
    };
    let previous = inner
        .last_match
        .borrow()
        .as_ref()
        .and_then(|(text, mode, offset)| {
            (text == &query && *mode == inner.mode.get()).then_some(*offset)
        });
    let needle = if let Some(pattern) = pattern {
        SearchNeedle::Bytes(pattern)
    } else {
        SearchNeedle::Text(query.clone())
    };
    // Forwards: from behind the last match; backwards: up to it. Without one,
    // from where the view is, which a backward search includes.
    let from = previous.map_or_else(
        || {
            let current = inner.current_offset.get();
            current.saturating_add(u64::from(backwards))
        },
        |offset| offset.saturating_add(u64::from(!backwards)),
    );
    inner.wrapped.set(None);
    let (cancel, generation) = replace_operation_cancel(inner);
    let worker_cancel = cancel.clone();
    let sender = inner.sender.clone();
    let mode = inner.mode.get();
    if let Err(error) = thread::Builder::new()
        .name("viewer-search".into())
        .spawn(move || {
            let needle = match &needle {
                SearchNeedle::Text(text) => Needle::Text(text),
                SearchNeedle::Bytes(bytes) => Needle::Bytes(bytes),
            };
            let result = file
                .search(needle, from, backwards, &worker_cancel)
                .map(|found| found.map(|found| (found.offset, found.wrapped.then_some(backwards))))
                .map_err(|error| error.to_string());
            let _ = sender.send((generation, Event::Search(query, mode, result)));
        })
    {
        inner.busy.set(false);
        inner
            .status
            // Translators: {error} is the reason the operation could not start.
            .set_text(&gettext("Cannot start search: {error}").fill(&[("error", &error)]));
    } else {
        inner.status.set_text(&gettext("Searching…"));
    }
}

pub(super) enum SearchNeedle {
    Text(String),
    Bytes(Vec<u8>),
}

pub(super) fn parse_hex(query: &str) -> Result<Vec<u8>, String> {
    let digits: Vec<char> = query.chars().filter(|ch| !ch.is_whitespace()).collect();
    if digits.is_empty() || !digits.len().is_multiple_of(2) {
        return Err(gettext("Hex search requires pairs of hexadecimal digits"));
    }
    let (pairs, _) = digits.as_chunks::<2>();
    pairs
        .iter()
        .map(|pair| {
            let high = pair[0]
                .to_digit(16)
                .ok_or_else(|| gettext("Hex search contains an invalid byte"))?;
            let low = pair[1]
                .to_digit(16)
                .ok_or_else(|| gettext("Hex search contains an invalid byte"))?;
            u8::try_from((high << 4) | low)
                .map_err(|_| gettext("Hex search contains an invalid byte"))
        })
        .collect()
}

pub(super) fn go_to_offset(inner: &Rc<Inner>, offset: u64) {
    let Some(file) = mode_file(inner) else {
        inner.status.set_text(&gettext("File is still loading"));
        return;
    };
    if offset > file.len() {
        inner
            .status
            .set_text(&gettext("Offset is beyond end of file"));
        return;
    }
    inner.current_offset.set(offset);
    inner.offset.set_text(&format!("0x{offset:X}"));
    if inner.mode.get() == ViewerMode::Hex {
        hex_goto(inner, offset);
        return;
    }
    if matches!(inner.mode.get(), ViewerMode::Preview | ViewerMode::Metadata) {
        inner
            .status
            .set_text(&gettext("Switch to text or hex to navigate"));
        return;
    }
    let progress = file.progress();
    if !progress.complete && offset >= progress.indexed_bytes {
        let _ = replace_operation_cancel(inner);
        inner.busy.set(false);
        inner.pending_offset.set(Some(offset));
        inner
            .status
            .set_text(&gettext("Waiting for offset to be indexed…"));
        return;
    }
    inner.pending_offset.set(None);
    let (cancel, generation) = replace_operation_cancel(inner);
    let sender = inner.sender.clone();
    if let Err(error) = thread::Builder::new()
        .name("viewer-goto".into())
        .spawn(move || {
            let result = file
                .line_for_offset(offset, &cancel)
                .map_err(|error| error.to_string());
            let _ = sender.send((generation, Event::GoTo(result)));
        })
    {
        inner.busy.set(false);
        inner
            .status
            // Translators: {error} is the reason the operation could not start.
            .set_text(&gettext("Cannot start offset lookup: {error}").fill(&[("error", &error)]));
    }
}

pub(super) fn replace_operation_cancel(inner: &Rc<Inner>) -> (CancelToken, u64) {
    let next = CancelToken::default();
    inner.operation_cancel.replace(next.clone()).cancel();
    let generation = inner.generation.get().wrapping_add(1);
    inner.generation.set(generation);
    inner.requested_line.set(None);
    inner.busy.set(true);
    (next, generation)
}

pub(super) fn notify_ready(inner: &Rc<Inner>) {
    let handler = inner.ready_handler.borrow_mut().take();
    if let Some(handler) = handler {
        handler();
    }
}
