use std::ffi::OsStr;
use std::io::{self};
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::thread;

use gtk::prelude::*;
use lcmd_core::CancelToken;
use lcmd_core::image::{self, PictureFormat};
use lcmd_core::plugin_viewer::{HEAD_BYTES, MAX_VIEWS, PluginViewers, Provider, TAIL_BYTES};
use lcmd_core::viewer::ViewerFile;

use super::formatted::mode_file;
use super::plugin;
use super::{
    CONTINUATION, Event, Found, Inner, LinesPage, NUMBER_WIDTH, POLL_INTERVAL, PageInfo, Position,
    ViewerMode, apply_image_transform, apply_syntax, clear_rows, drop_last_line, focus_content,
    format_lines, go_to_offset, hex_goto, hex_set_top, hex_visible_rows, mark_mode, notify_ready,
    page_lines, replace_operation_cancel, request_lines, root_focus_is_editable, rows_append,
    rows_prepend, rows_remove_back, rows_remove_front, scroll_text_to_end_later, set_mode,
    show_page, update_lines_status, window_pages,
};
use crate::i18n::{Fill, gettext, ngettext};
use crate::viewer::pictures::LoadError;
use crate::viewer::view_memory::Recall;

/// Splits a formatted row into its line-number gutter and the text: the
/// number and two spaces for the first row of a line, the continuation marker
/// and the number for a later row of a wrapped line.
pub(super) fn split_row(row: &str) -> (&str, &str) {
    if row.starts_with(CONTINUATION) {
        return row.split_at((CONTINUATION.len_utf8() + NUMBER_WIDTH + 2).min(row.len()));
    }
    let lead = row.len() - row.trim_start().len();
    let digits = row[lead..]
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(row.len() - lead);
    let split = (lead + digits + 2).min(row.len());
    row.split_at(split)
}

/// Adds the search match colours (on top of anything already in the list).
#[allow(deprecated)] // Named theme colors require StyleContext on GTK 4.14.
pub(super) fn add_match_attributes(
    attributes: &gtk::pango::AttrList,
    label: &gtk::Label,
    start: u32,
    end: u32,
) {
    let context = label.style_context();
    if let (Some(background), Some(foreground)) = (
        context.lookup_color("accent_bg_color"),
        context.lookup_color("accent_fg_color"),
    ) {
        for (color, background) in [(background, true), (foreground, false)] {
            let [red, green, blue] = [color.red(), color.green(), color.blue()].map(color_channel);
            let mut attribute: gtk::pango::Attribute = if background {
                gtk::pango::AttrColor::new_background(red, green, blue)
            } else {
                gtk::pango::AttrColor::new_foreground(red, green, blue)
            }
            .into();
            attribute.set_start_index(start);
            attribute.set_end_index(end);
            attributes.insert(attribute);
        }
    }
    let mut underline: gtk::pango::Attribute =
        gtk::pango::AttrInt::new_underline(gtk::pango::Underline::Single).into();
    underline.set_start_index(start);
    underline.set_end_index(end);
    attributes.insert(underline);
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn color_channel(channel: f32) -> u16 {
    (channel.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16
}

#[allow(clippy::too_many_lines)] // The reset of the state, then the worker.
pub(super) fn start_open(inner: &Rc<Inner>, encoding: String, force_text: bool) {
    if inner.closed.get() {
        return;
    }
    inner.open_cancel.replace(CancelToken::default()).cancel();
    let cancel = inner.open_cancel.borrow().clone();
    let (_, generation) = replace_operation_cancel(inner);
    super::selection::clear(inner);
    super::selection::cancel(inner);
    if let Some(file) = inner.file.borrow_mut().take() {
        file.cancel();
    }
    inner.unpacked.take();
    inner.unpack_error.take();
    inner.status.set_wrap(false);
    inner.status.set_ellipsize(gtk::pango::EllipsizeMode::End);
    super::formatted::forget(inner);
    super::preview::forget(inner);
    plugin::forget(inner);
    inner.forced_text.set(force_text);
    inner.watch.stamp.set(None);
    inner.watch.encoding.replace(encoding.clone());
    inner.watch.banner.set_revealed(false);
    inner.format_line.set(0);
    clear_rows(inner);
    inner.highlight.set(None);
    inner.next_line.set(0);
    inner.first_line.set(0);
    inner.partial_indexed_bytes.set(None);
    inner.current_offset.set(0);
    inner.hex_top.set(0);
    inner.text_end_pending.set(false);
    inner.position.set(Position::Released);
    inner.pending_offset.set(None);
    inner.last_match.replace(None);
    inner.status.set_text(&gettext("Loading…"));
    let path = inner.path.clone();
    let name = inner.name.clone();
    let sender = inner.sender.clone();
    let gate = inner.open_gate.clone();
    let preview = !inner.full;
    let watched = inner.member.is_none();
    // The folder of a member, which its temporary copy does not tell.
    let member_folder = inner
        .member
        .as_ref()
        .and_then(|member| lcmd_core::parent_location(&member.location))
        .and_then(|folder| lcmd_core::location::location_name(&folder));
    let viewers = Arc::clone(crate::plugins::viewers::viewers());
    if let Err(error) = thread::Builder::new()
        .name("viewer-open".into())
        .spawn(move || {
            if cancel.is_cancelled() {
                return;
            }
            // Before the reading: a change during it is seen afterwards.
            let stamp = watched
                .then(|| super::watch::Stamp::of(&path).ok())
                .flatten();
            let watch = if watched {
                super::watch::paths_of(&path)
            } else {
                Vec::new()
            };
            let opened = if encoding.is_empty() {
                open_regular_file(&path, None)
            } else {
                open_regular_file(&path, Some(&encoding))
            };
            let result = match opened {
                Ok(file) => {
                    let file = Arc::new(file);
                    if cancel.is_cancelled() {
                        file.cancel();
                        return;
                    }
                    file.read_bytes(0, 4096, &cancel).map(|sample| {
                        let mode = if force_text {
                            ViewerMode::Text
                        } else if preview
                            && lcmd_core::metadata::is_certificate_text(
                                &sample,
                                &name.to_string_lossy(),
                            )
                        {
                            // The preview describes certificates and keys
                            // (and never shows a key's text).
                            ViewerMode::Metadata
                        } else {
                            detect_mode(&sample, name.as_os_str())
                        };
                        let picture = image::recognise(&sample, name.as_os_str()).is_some();
                        let packed = (!picture)
                            .then(|| super::unpacked::Packed::of(&name.to_string_lossy(), &sample))
                            .flatten();
                        let found = Found {
                            packed,
                            stamp,
                            watch,
                            mode,
                            picture,
                            certificate: preview
                                && lcmd_core::metadata::is_certificate_text(
                                    &sample,
                                    &name.to_string_lossy(),
                                ),
                            plugins: plugin_views(&viewers, &file, &name, &sample, &cancel),
                        };
                        // A drawing can be read as text too (when it is not
                        // compressed), with colours and reformatted.
                        let drawing = mode == ViewerMode::Preview
                            && image::recognise(&sample, name.as_os_str())
                                == Some(PictureFormat::Svg)
                            && !looks_binary(&sample);
                        let language = if mode == ViewerMode::Text || drawing {
                            super::syntax::detect_message(
                                member_folder.as_deref().and_then(std::ffi::OsStr::to_str),
                                &name,
                                &sample,
                            )
                            .or_else(|| super::syntax::detect_language(&name, &sample))
                        } else {
                            None
                        };
                        (file, found, language)
                    })
                }
                Err(error) => Err(error),
            }
            .map_err(|error| error.to_string());
            let _gate = gate.lock().ok();
            if !cancel.is_cancelled() {
                let _ = sender.send((generation, Event::Open(result)));
            }
        })
    {
        inner.busy.set(false);
        inner
            .status
            // Translators: {error} is the reason the viewer could not start.
            .set_text(&gettext("Cannot start viewer: {error}").fill(&[("error", &error)]));
    }
}

/// The views of plugins for the file, by its name and its start and end.
fn plugin_views(
    viewers: &PluginViewers,
    file: &ViewerFile,
    name: &Path,
    sample: &[u8],
    cancel: &CancelToken,
) -> Vec<Provider> {
    let Some(name) = name.file_name() else {
        return Vec::new();
    };
    let tail = if viewers.has_signatures() {
        let from = file.len().saturating_sub(TAIL_BYTES as u64);
        file.read_bytes(from, TAIL_BYTES, cancel)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    viewers.matching(
        &name.to_string_lossy(),
        &sample[..sample.len().min(HEAD_BYTES)],
        &tail,
    )
}

pub(super) fn open_regular_file(path: &Path, encoding: Option<&str>) -> io::Result<ViewerFile> {
    if !path.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            gettext("not a regular file"),
        ));
    }
    if let Some(label) = encoding {
        ViewerFile::open_with_label(path, label)
    } else {
        ViewerFile::open(path, None)
    }
}

pub(super) fn detect_mode(bytes: &[u8], name: &OsStr) -> ViewerMode {
    if image::recognise(bytes, name).is_some() {
        ViewerMode::Preview
    } else if looks_binary(bytes) {
        ViewerMode::Hex
    } else {
        ViewerMode::Text
    }
}

pub(super) fn looks_binary(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return false;
    }
    if bytes.contains(&0) {
        return true;
    }
    let controls = bytes
        .iter()
        .filter(|&&byte| byte < 0x20 && !matches!(byte, b'\n' | b'\r' | b'\t' | 0x0C))
        .count();
    !bytes.is_empty() && controls * 10 > bytes.len()
}

pub(super) fn start_polling(inner: &Rc<Inner>) {
    let inner = Rc::downgrade(inner);
    glib::timeout_add_local(POLL_INTERVAL, move || {
        let Some(inner) = inner.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if inner.closed.get() {
            return glib::ControlFlow::Break;
        }
        // A panic must never unwind into the C main loop, which aborts the whole
        // application; report it in the viewer instead.
        let tick = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| poll_once(&inner)));
        tick.unwrap_or_else(|_| {
            inner.busy.set(false);
            inner
                .status
                .set_text(&gettext("Internal viewer error (see the terminal output)"));
            glib::ControlFlow::Continue
        })
    });
}

/// Receives worker events and advances pending navigation. No `RefCell` borrow is
/// held while an event handler runs, because handlers may replace the same cells.
pub(super) fn poll_once(inner: &Rc<Inner>) -> glib::ControlFlow {
    let mut finished = false;
    loop {
        let received = inner.receiver.borrow().try_recv();
        match received {
            Ok((generation, event)) if generation == inner.generation.get() => {
                inner.busy.set(false);
                handle_event(inner, event);
            }
            Ok(_) => {}
            Err(mpsc::TryRecvError::Empty) => break,
            Err(mpsc::TryRecvError::Disconnected) => {
                finished = true;
                break;
            }
        }
    }
    super::speech::poll(inner);
    let file = inner.file.borrow().clone();
    if inner.mode.get() == ViewerMode::Hex
        && file.is_some()
        && hex_visible_rows(inner) != inner.hex_rows.get()
    {
        // The view was resized (or just allocated): show as many rows as fit.
        hex_set_top(inner, inner.hex_top.get(), false);
    }
    if let Some(file) = mode_file(inner) {
        let progress = file.progress();
        if let Some(error) = progress.error {
            // Translators: {error} is the reason indexing the file failed.
            inner
                .status
                .set_text(&gettext("Indexing failed: {error}").fill(&[("error", &error)]));
        } else if let Some(offset) = inner.pending_offset.get() {
            if !inner.busy.get() && (progress.complete || offset < progress.indexed_bytes) {
                inner.pending_offset.set(None);
                go_to_offset(inner, offset);
            }
        } else if plugin::shows_text(inner)
            && !inner.busy.get()
            && inner
                .partial_indexed_bytes
                .get()
                .is_some_and(|bytes| progress.complete || progress.indexed_bytes > bytes)
        {
            inner.partial_indexed_bytes.set(None);
            if drop_last_line(inner) {
                request_lines(inner, inner.next_line.get(), false);
            }
        } else if plugin::shows_text(inner)
            && !inner.busy.get()
            && inner.requested_line.get().is_none()
            && inner.store.n_items() == 0
            && progress.line_count > 0
        {
            request_lines(inner, 0, false);
        } else if !progress.complete
            && plugin::shows_text(inner)
            && inner.store.n_items() == 0
            && inner.position.get() == Position::Released
        {
            // Translators: status while a file is indexed; {size} is the amount
            // read so far, such as "1.5 MiB".
            let text = ngettext(
                "Indexing: {size}, 1 line",
                "Indexing: {size}, {n} lines",
                progress.line_count,
            );
            inner.status.set_text(&text.fill(&[(
                "size",
                &crate::appearance::size_format::format(progress.indexed_bytes),
            )]));
        }
    }
    if finished {
        glib::ControlFlow::Break
    } else {
        glib::ControlFlow::Continue
    }
}

#[allow(clippy::too_many_lines)] // The event dispatcher keeps all UI state transitions together.
pub(super) fn handle_event(inner: &Rc<Inner>, event: Event) {
    match event {
        Event::Open(Err(error)) => {
            // Translators: {error} is the reason the file could not be opened.
            let text = gettext("Cannot open file: {error}").fill(&[("error", &error)]);
            inner.status.set_text(&text);
            if inner.full {
                super::speech::status(inner);
            }
            super::immersive::release(inner);
            super::immersive::show_error(inner, &text);
            notify_ready(inner);
        }
        Event::Open(Ok((file, found, language))) => {
            // The views of a plugin read the file as it is.
            if let Some(packed) = found.packed
                && found.plugins.is_empty()
            {
                let (file_again, found_again) = (Arc::clone(&file), found.clone());
                if super::unpacked::start(inner, file_again, found_again, language, packed).is_ok()
                {
                    return;
                }
            }
            opened(inner, &file, &found, language);
        }
        Event::Unpacked(unpacked) => {
            let unpacked = *unpacked;
            match unpacked.content {
                Ok(content) => {
                    inner.unpacked.replace(content);
                }
                Err(error) => {
                    inner.unpack_error.replace(Some(error));
                }
            }
            opened(inner, &unpacked.file, &unpacked.found, unpacked.language);
            let failed = inner.unpack_error.borrow().is_some();
            if failed || super::unpacked::incomplete(inner) {
                wrap_status(inner);
            }
            if failed && inner.full {
                super::speech::status(inner);
            }
        }
        Event::Lines(Err(error)) | Event::LinesBefore(Err(error)) => {
            inner.requested_line.set(None);
            // Translators: {error} is the reason the text could not be read.
            inner
                .status
                .set_text(&gettext("Cannot read text: {error}").fill(&[("error", &error)]));
            notify_ready(inner);
        }
        Event::Lines(Ok(LinesPage {
            start,
            requested,
            indexed_bytes,
            lines,
            target,
        })) => {
            inner.requested_line.set(None);
            if requested != inner.next_line.get() {
                return;
            }
            if start != requested {
                // The end of the file: the page was trimmed from the front.
                inner.first_line.set(start);
                inner.next_line.set(start);
            }
            if start == inner.first_line.get() {
                inner.highlight.set(
                    target
                        .as_ref()
                        .and_then(|target| target.range.map(|(from, to)| (target.row, from, to))),
                );
            }
            inner.partial_indexed_bytes.set(
                lines
                    .last()
                    .filter(|line| line.partial)
                    .map(|_| indexed_bytes),
            );
            let formatted = format_lines(&lines, inner.wrap.get());
            let last_line_rows = formatted.last_line_rows;
            rows_append(inner, &formatted);
            // Past the end of the file there is nothing to read. Such an empty
            // page must not count: it would push the text out of the window.
            if !lines.is_empty() {
                let mut pages = inner.pages.borrow_mut();
                let rows = u32::try_from(formatted.strings.len()).unwrap_or(u32::MAX);
                match pages.back_mut() {
                    Some(last) if inner.merge_next.take() => {
                        last.lines += lines.len() as u64;
                        last.rows += rows;
                        last.last_line_rows = last_line_rows;
                    }
                    _ => pages.push_back(PageInfo {
                        lines: lines.len() as u64,
                        rows,
                        last_line_rows,
                    }),
                }
            }
            inner.next_line.set(start + lines.len() as u64);
            loop {
                let dropped = {
                    let mut pages = inner.pages.borrow_mut();
                    if pages.len() > window_pages(inner) as usize {
                        pages.pop_front()
                    } else {
                        None
                    }
                };
                let Some(dropped) = dropped else { break };
                rows_remove_front(inner, dropped.rows);
                inner.first_line.set(inner.first_line.get() + dropped.lines);
            }
            if let Some(target) = target.filter(|target| target.row > 0) {
                // A match deep inside a wrapped line.
                inner
                    .list
                    .scroll_to(target.row, gtk::ListScrollFlags::NONE, None);
            }
            update_lines_status(inner);
            if inner.text_end_pending.replace(false) {
                scroll_text_to_end_later(inner);
            }
            notify_ready(inner);
        }
        Event::LinesBefore(Ok(LinesPage { start, lines, .. })) => {
            inner.requested_line.set(None);
            if start + lines.len() as u64 != inner.first_line.get() {
                return;
            }
            // The match highlight belongs to the old first row.
            inner.highlight.set(None);
            let formatted = format_lines(&lines, inner.wrap.get());
            rows_prepend(inner, &formatted);
            inner.pages.borrow_mut().push_front(PageInfo {
                lines: lines.len() as u64,
                rows: u32::try_from(formatted.strings.len()).unwrap_or(u32::MAX),
                last_line_rows: formatted.last_line_rows,
            });
            inner.first_line.set(start);
            let dropped = {
                let mut pages = inner.pages.borrow_mut();
                if pages.len() > window_pages(inner) as usize {
                    pages.pop_back()
                } else {
                    None
                }
            };
            if let Some(dropped) = dropped {
                rows_remove_back(inner, dropped.rows);
                inner.partial_indexed_bytes.set(None);
                inner.next_line.set(inner.next_line.get() - dropped.lines);
            }
            update_lines_status(inner);
        }
        Event::Search(query, mode, _)
            if query != inner.search.text() || mode != inner.mode.get() => {}
        Event::Search(_, _, Err(error)) => {
            // Translators: {error} is the reason the search failed.
            inner
                .status
                .set_text(&gettext("Search failed: {error}").fill(&[("error", &error)]));
            super::speech::status(inner);
        }
        Event::Search(_, _, Ok(None)) => {
            // A search that left the preview found nothing: show the text.
            if plugin::shows_text(inner) && inner.store.n_items() == 0 {
                super::modes::reload_text_at(inner, inner.first_line.get());
                inner.position.set(Position::Held);
            }
            inner.status.set_text(&gettext("No match found"));
            super::speech::status(inner);
        }
        Event::Search(query, mode, Ok(Some((offset, wrapped)))) => {
            inner.wrapped.set(wrapped);
            inner.current_offset.set(offset);
            inner.last_match.replace(Some((query, mode, offset)));
            inner.offset.set_text(&format!("0x{offset:X}"));
            go_to_offset(inner, offset);
            // The hex view has written its line already; the text view
            // writes it when the line of the match is known.
            if inner.mode.get() == ViewerMode::Hex
                && let Some(backwards) = inner.wrapped.take()
            {
                inner
                    .status
                    .set_text(&wrapped_status(inner, backwards, None));
            }
            inner.position.set(Position::Held);
            super::speech::matched(inner, wrapped);
        }
        Event::GoTo(Err(error)) => inner.status.set_text(
            // Translators: {error} is the reason the offset could not be reached.
            &gettext("Cannot go to offset: {error}").fill(&[("error", &error)]),
        ),
        Event::GoTo(Ok(None)) => {
            let progress = mode_file(inner).map(|file| file.progress());
            if progress.as_ref().is_some_and(|progress| !progress.complete) {
                inner.pending_offset.set(Some(inner.current_offset.get()));
                inner
                    .status
                    .set_text(&gettext("Waiting for offset to be indexed…"));
            } else {
                if mode_file(inner).is_some_and(|file| file.is_empty()) {
                    // Translators: viewer status for a file of 0 bytes.
                    inner.status.set_text(&gettext("Empty file"));
                } else {
                    inner.status.set_text(&gettext("No text at this offset"));
                }
                // No rows will follow: this is all there is to show.
                notify_ready(inner);
            }
        }
        Event::GoTo(Ok(Some(line))) => {
            if plugin::shows_text(inner) {
                // Jumping to the end loads the last page so scrolling up works.
                let start = if inner.text_end_pending.get() {
                    line.saturating_sub(u64::from(page_lines(inner)) - 1)
                } else {
                    line
                };
                clear_rows(inner);
                inner.first_line.set(start);
                inner.partial_indexed_bytes.set(None);
                inner.next_line.set(start);
                request_lines(inner, start, inner.text_end_pending.get());
                inner.text_view.vadjustment().set_value(0.0);
            }
            let text = if let Some(backwards) = inner.wrapped.take() {
                wrapped_status(inner, backwards, Some(line))
            } else {
                // Translators: viewer status; {offset} is a hexadecimal file offset
                // such as "0x1F4" and {line} a line number.
                gettext("Offset {offset} — line {line}").fill(&[
                    ("offset", &format!("0x{:X}", inner.current_offset.get())),
                    ("line", &(line + 1)),
                ])
            };
            inner.status.set_text(&text);
        }
        Event::Format(result) => super::formatted::handle_format(inner, result),
        Event::Document(result) => super::preview::handle_document(inner, result),
        Event::Image(Err(error)) => {
            super::immersive::release(inner);
            image_failed(inner, &error);
            notify_ready(inner);
        }
        Event::Drawn(size, texture) => {
            if inner.drawing.borrow().is_some() {
                inner.drawn.set(size);
                inner.image.set_paintable(Some(&texture));
            }
        }
        Event::Image(Ok(picture)) => {
            let (width, height) = picture.size;
            show_picture(inner, picture);
            // Translators: viewer status; the width and height of an image in pixels.
            inner.status.set_text(
                &gettext("Image {width} × {height}")
                    .fill(&[("width", &width), ("height", &height)]),
            );
            notify_ready(inner);
        }
        Event::Plugin(index, result) => plugin::handle(inner, index, result),
    }
}

/// The file is open (and unpacked): show it.
fn opened(
    inner: &Rc<Inner>,
    file: &Arc<ViewerFile>,
    found: &Found,
    language: Option<&'static lcmd_core::viewer::syntax::Language>,
) {
    inner.file.replace(Some(Arc::clone(file)));
    inner.watch.stamp.set(found.stamp);
    inner.watch.paths.replace(found.watch.clone());
    super::watch::start(inner);
    inner.syntax_detected.set(language);
    inner.picture.set(found.picture);
    apply_syntax(inner, false);
    plugin::set_views(inner, found.plugins.clone());
    let mode = opening_mode(inner, found);
    // Full screen shows images only: a file that only has the name of
    // one gets the decoder's error. A picture that only a plugin reads
    // is shown by it.
    let mode = if inner.immersive.get() {
        picture_view(found).unwrap_or(ViewerMode::Preview)
    } else {
        mode
    };
    set_mode(inner, mode);
    if !matches!(mode, ViewerMode::Metadata | ViewerMode::Plugin(_)) {
        // Translators: viewer status; {path} is the file and {encoding}
        // its text encoding, such as "UTF-8".
        inner.status.set_text(
            &gettext("{path} — {encoding}").fill(&[
                ("path", &super::modes::shown_name(inner)),
                (
                    "encoding",
                    &super::unpacked::text_file(inner)
                        .map_or(file.encoding(), |shown| shown.encoding())
                        .name(),
                ),
            ]),
        );
    }
}

/// Shows the status whole, on several lines in a narrow pane.
fn wrap_status(inner: &Inner) {
    inner.status.set_ellipsize(gtk::pango::EllipsizeMode::None);
    inner.status.set_wrap(true);
}

/// The status of a match found by going round the file (`backwards`: from its
/// end), with its `line` in the text views.
fn wrapped_status(inner: &Inner, backwards: bool, line: Option<u64>) -> String {
    let offset = format!("0x{:X}", inner.current_offset.get());
    let Some(line) = line else {
        return if backwards {
            // Translators: viewer status; {offset} is a hexadecimal file offset.
            gettext("Search continued from the end: offset {offset}")
        } else {
            // Translators: viewer status; {offset} is a hexadecimal file offset.
            gettext("Search continued from the top: offset {offset}")
        }
        .fill(&[("offset", &offset)]);
    };
    if backwards {
        // Translators: viewer status; {offset} is a hexadecimal file offset such
        // as "0x1F4" and {line} a line number.
        gettext("Search continued from the end: offset {offset}, line {line}")
    } else {
        // Translators: viewer status; {offset} is a hexadecimal file offset such
        // as "0x1F4" and {line} a line number.
        gettext("Search continued from the top: offset {offset}, line {line}")
    }
    .fill(&[("offset", &offset), ("line", &(line + 1))])
}

/// The picture of the file as it is now (for a file that changed).
pub(super) fn load_again(
    path: std::path::PathBuf,
    name: &OsStr,
) -> Result<crate::viewer::pictures::Picture, LoadError> {
    super::modes::load_image(path, name, &CancelToken::default())
}

/// Puts a picture on the image page.
pub(super) fn show_picture(inner: &Rc<Inner>, picture: crate::viewer::pictures::Picture) {
    let (width, height) = picture.size;
    inner.image_size.set(Some((width, height)));
    inner
        .drawn
        .set((picture.texture.width(), picture.texture.height()));
    inner.drawing.replace(picture.drawing);
    inner.image.set_paintable(Some(&picture.texture));
    apply_image_transform(inner);
    super::immersive::release(inner);
}

/// The view of a plugin that shows the file as a picture, for a file that is
/// none to lcmd.
fn picture_view(found: &Found) -> Option<ViewerMode> {
    if found.picture {
        return None;
    }
    found
        .plugins
        .iter()
        .take(MAX_VIEWS)
        .zip(0_u8..)
        .find(|(view, _)| view.is_picture())
        .map(|(_, index)| ViewerMode::Plugin(index))
}

/// The view a file opens in: the one remembered for its type, the one carried
/// from the previous file of a list, or the one its content asks for.
fn opening_mode(inner: &Inner, found: &Found) -> ViewerMode {
    // The preview pane shows what a file is rather than its raw bytes: binary
    // content opens in the metadata view, and so does a CUE sheet (text that
    // describes a CD image).
    let cue_sheet = inner
        .name
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("cue"));
    let own = if !inner.full && (found.mode == ViewerMode::Hex || cue_sheet) {
        ViewerMode::Metadata
    } else {
        found.mode
    };
    inner.fallback_mode.set(own);
    // The view of a plugin opens its files, except for the pictures lcmd
    // reads itself and for keys and certificates in the preview.
    let normal = if !found.plugins.is_empty() && !found.picture && !found.certificate {
        ViewerMode::Plugin(0)
    } else {
        own
    };
    inner.from_memory.set(false);
    let preferred = inner.preferred_mode.take().filter(|_| inner.full);
    // Another encoding, or full screen (images only): the memory plays no part,
    // and the normal view of the file stays as found when it first opened.
    let forced = inner.forced_text.get();
    if !forced {
        inner.normal_mode.set(normal);
    }
    let memory = inner.memory.borrow().clone();
    let recall = match (memory, super::modes::file_type(inner)) {
        (Some(memory), Some(key)) if !forced && !inner.immersive.get() => memory.recall(&key),
        _ => Recall::Off,
    };
    // Formatted only where this file can be reformatted, Preview only where
    // there is one.
    let showable = |mode: &ViewerMode| match mode {
        ViewerMode::Formatted => inner.format_kind.get().is_some(),
        ViewerMode::Preview => super::preview::kind(inner).is_some(),
        ViewerMode::Plugin(index) => usize::from(*index) < found.plugins.len(),
        _ => true,
    };
    // A view of a plugin is remembered by its name; one that is off now is
    // not there.
    let recall = match recall {
        Recall::Plugin(key) => found
            .plugins
            .iter()
            .zip(0_u8..)
            .find(|(view, _)| view.key() == key)
            .map_or(Recall::Nothing, |(_, index)| {
                Recall::View(ViewerMode::Plugin(index))
            }),
        other => other,
    };
    match recall {
        Recall::Off => preferred.filter(showable).unwrap_or(normal),
        Recall::Nothing | Recall::Plugin(_) => normal,
        Recall::View(mode) => {
            // The preview never shows a key's text on its own.
            let hidden = found.certificate && mode != ViewerMode::Metadata;
            // A file above the size limit would be formatted only in part,
            // which the user may ask for but does not get unasked.
            let partial = mode == ViewerMode::Formatted
                && super::unpacked::text_file(inner)
                    .is_some_and(|file| file.len() > inner.syntax_limit.get());
            if !hidden && !partial && showable(&mode) {
                inner.from_memory.set(true);
                mode
            } else {
                normal
            }
        }
    }
}

/// A file that cannot be shown as an image: in full screen the reason takes
/// its place, and so it does in the viewer when there is no decoder for the
/// format (Quick View shows the metadata with it). Else the viewer falls back
/// to the text of a drawing, or to the bytes.
fn image_failed(inner: &Rc<Inner>, error: &LoadError) {
    if matches!(error, LoadError::NoDecoder { .. }) {
        no_decoder(inner, &error.to_string());
        return;
    }
    let drawing = matches!(error, LoadError::Drawing(_)) && inner.syntax_detected.get().is_some();
    let unavailable = if drawing {
        // Translators: {error} is the reason the image could not be shown.
        gettext("Image preview unavailable ({error}); showing the text instead")
    } else {
        // Translators: {error} is the reason the image could not be shown.
        gettext("Image preview unavailable ({error}); showing bytes instead")
    }
    .fill(&[("error", error)]);
    if inner.immersive.get() {
        // Translators: {error} is the reason the image could not be shown.
        let text = gettext("Cannot show the image: {error}").fill(&[("error", error)]);
        inner.status.set_text(&unavailable);
        super::immersive::show_error(inner, &text);
        return;
    }
    if drawing {
        mark_mode(inner, ViewerMode::Text);
        show_page(inner, "text");
        super::modes::reload_text_at(inner, 0);
        // The page that loads now must not replace the reason.
        inner.position.set(Position::Held);
    } else {
        mark_mode(inner, ViewerMode::Hex);
        show_page(inner, "hex");
        hex_goto(inner, 0);
    }
    inner.fallback.set(true);
    inner.status.set_text(&unavailable);
}

/// Says that nothing here can decode the image, and what can be done.
fn no_decoder(inner: &Rc<Inner>, text: &str) {
    if inner.full {
        inner.no_decoder.set(true);
        mark_mode(inner, ViewerMode::Preview);
        inner.error_label.set_text(text);
        show_page(inner, "error");
        crate::a11y::announce(&inner.error_label, text);
        if !root_focus_is_editable(&inner.stack) {
            focus_content(inner);
        }
        inner.status.set_text(&super::modes::shown_name(inner));
    } else {
        set_mode(inner, ViewerMode::Metadata);
        // The whole sentence, on several lines in a narrow pane.
        inner.status.set_ellipsize(gtk::pango::EllipsizeMode::None);
        inner.status.set_wrap(true);
        inner.status.set_text(text);
    }
    inner.fallback.set(true);
}
