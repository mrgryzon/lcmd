use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::image::{self, PictureFormat};
use lcmd_core::{CancelToken, RememberedView};

use super::formatted::request_format;
use super::preview;
use super::text::update_lines_status;
use super::{
    Event, Inner, MAX_IMAGE_BYTES, Position, ViewerMode, clear_rows, focus_content, go_to_offset,
    replace_operation_cancel, request_lines, root_focus_is_editable, show_page,
};
use crate::i18n::{Fill, gettext};
use crate::viewer::pictures::{self, LoadError, Picture};

/// How long the scale of a drawing must stay the same before it is rendered
/// for it (zooming and resizing come in many steps).
const REDRAW_DELAY: Duration = Duration::from_millis(150);

pub(super) fn set_mode(inner: &Rc<Inner>, mode: ViewerMode) {
    if inner.closed.get() || inner.file.borrow().is_none() {
        return;
    }
    if mode == ViewerMode::Formatted && inner.format_kind.get().is_none() {
        return;
    }
    if mode == ViewerMode::Preview && preview::kind(inner).is_none() {
        return;
    }
    if let ViewerMode::Plugin(index) = mode
        && super::plugin::provider(inner, index).is_none()
    {
        return;
    }
    // Between a document and its text the place is kept, by the line on top.
    let from_text = inner.mode.get() == ViewerMode::Text && inner.store.n_items() > 0;
    let top_line = if from_text && mode == ViewerMode::Preview {
        top_visible_line(&inner.list, &inner.text_view)
    } else {
        None
    };
    let document_line = (preview::shows_document(inner) && mode == ViewerMode::Text)
        .then(|| inner.document.top_line())
        .flatten();
    let _ = replace_operation_cancel(inner);
    inner.busy.set(false);
    inner.pending_offset.set(None);
    inner.last_match.replace(None);
    inner.position.set(Position::Released);
    // Offsets of the formatted text and of a plugin's are not those of the
    // file.
    let foreign = |mode| matches!(mode, ViewerMode::Formatted | ViewerMode::Plugin(_));
    if inner.mode.get() != mode && (foreign(inner.mode.get()) || foreign(mode))
        || super::unpacked::changes_file(inner, inner.mode.get(), mode)
    {
        inner.current_offset.set(0);
        inner.offset.set_text("0x0");
    }
    mark_mode(inner, mode);
    // The image page holds the picture of one source.
    let image_from = match mode {
        ViewerMode::Preview => Some(None),
        ViewerMode::Plugin(index) => Some(Some(index)),
        _ => None,
    };
    if let Some(from) = image_from
        && inner.plugins.image_from.replace(from) != from
    {
        inner.image.set_paintable(None::<&gtk::gdk::Paintable>);
        inner.image_size.set(None);
        inner.drawing.replace(None);
    }
    if let ViewerMode::Plugin(index) = mode {
        super::plugin::show(inner, index);
    } else {
        show_page(
            inner,
            match mode {
                ViewerMode::Text | ViewerMode::Formatted => "text",
                ViewerMode::Hex => "hex",
                ViewerMode::Preview if preview::shows_document(inner) => "document",
                ViewerMode::Preview => "image",
                ViewerMode::Metadata => "metadata",
                ViewerMode::Plugin(_) => return,
            },
        );
        // A plugin's text hides the list on the same page.
        inner
            .syntax_list
            .set_visible(matches!(mode, ViewerMode::Text | ViewerMode::Formatted));
    }
    match mode {
        ViewerMode::Plugin(_) => {}
        ViewerMode::Text => {
            if let Some(line) = document_line {
                show_line(inner, line);
            } else {
                go_to_offset(inner, inner.current_offset.get());
            }
        }
        ViewerMode::Formatted => {
            if inner.formatted.borrow().is_some() {
                go_to_offset(inner, 0);
            } else {
                request_format(inner);
            }
        }
        ViewerMode::Hex => hex_goto(inner, inner.current_offset.get()),
        ViewerMode::Preview if preview::shows_document(inner) => {
            preview::show_document(inner, top_line);
        }
        ViewerMode::Preview => request_image(inner),
        ViewerMode::Metadata => {
            show_metadata(inner);
            inner
                .status
                // Translators: viewer status; {path} is the viewed file.
                .set_text(&gettext("Metadata — {path}").fill(&[("path", &shown_name(inner))]));
        }
    }
    // Keys act on the content right after a mode switch (not on a toolbar button).
    if inner.full && !root_focus_is_editable(&inner.stack) {
        focus_content(inner);
    }
}

/// Shows the view the user picked (button, key or command) and remembers it
/// for the files of this type. The views lcmd switches to itself go through
/// [`set_mode`] and are not remembered.
pub(super) fn pick_mode(inner: &Rc<Inner>, mode: ViewerMode) {
    if mode == ViewerMode::Preview
        && inner.file.borrow().is_some()
        && preview::kind(inner).is_none()
    {
        inner.status.set_text(&gettext("This file has no preview"));
        return;
    }
    set_mode(inner, mode);
    if inner.mode.get() == mode {
        super::speech::jumped(inner);
    }
    // Refused (no file yet, nothing to format), or full screen.
    if inner.closed.get()
        || inner.file.borrow().is_none()
        || inner.mode.get() != mode
        || inner.immersive.get()
    {
        return;
    }
    inner.from_memory.set(false);
    let memory = inner.memory.borrow().clone();
    if let Some(memory) = memory
        && let Some(key) = file_type(inner)
        && let Some(view) = remembered(inner, mode)
    {
        memory.chosen(&key, &view, mode == inner.normal_mode.get());
    }
}

/// `mode` as it is stored; a view of a plugin goes by its name.
fn remembered(inner: &Inner, mode: ViewerMode) -> Option<RememberedView> {
    Some(match mode {
        ViewerMode::Text => RememberedView::Text,
        ViewerMode::Formatted => RememberedView::Formatted,
        ViewerMode::Hex => RememberedView::Hex,
        ViewerMode::Preview => RememberedView::Preview,
        ViewerMode::Metadata => RememberedView::Metadata,
        ViewerMode::Plugin(index) => {
            RememberedView::Plugin(super::plugin::provider(inner, index)?.key())
        }
    })
}

/// The type the views of this file are remembered under.
pub(super) fn file_type(inner: &Inner) -> Option<String> {
    lcmd_core::view_key(&inner.name.file_name()?.to_string_lossy())
}

/// Records the mode and shows it in the toolbar's toggle group.
pub(super) fn mark_mode(inner: &Rc<Inner>, mode: ViewerMode) {
    super::select_input::release(inner);
    super::selection::clear(inner);
    super::selection::cancel(inner);
    inner.fallback.set(false);
    inner.mode.set(mode);
    let index = match mode {
        ViewerMode::Text => 0,
        ViewerMode::Hex => 1,
        ViewerMode::Preview => 2,
        ViewerMode::Metadata => 3,
        ViewerMode::Formatted => 4,
        ViewerMode::Plugin(index) => {
            if let Some(button) = inner.plugins.buttons.get(usize::from(index)) {
                button.set_active(true);
            }
            return;
        }
    };
    inner.mode_buttons[index].set_active(true);
}

/// Switches line wrapping of the text view, keeping the top logical line.
pub(super) fn apply_wrap(inner: &Rc<Inner>, wrap: bool) {
    if inner.wrap.get() == wrap {
        return;
    }
    let top = top_visible_line(&inner.list, &inner.text_view);
    inner.wrap.set(wrap);
    inner.position.set(Position::Released);
    inner.text_view.set_hscrollbar_policy(if wrap {
        gtk::PolicyType::Never
    } else {
        gtk::PolicyType::Automatic
    });
    inner.text_view.hadjustment().set_value(0.0);
    if super::plugin::shows_text(inner)
        && inner.file.borrow().is_some()
        && inner.store.n_items() > 0
    {
        // Rows keep the label settings they were bound with: load the window
        // again, starting at the line that was on top.
        reload_text_at(inner, top.unwrap_or_else(|| inner.first_line.get()));
    }
    let handler = inner.wrap_handler.borrow().clone();
    if let Some(handler) = handler {
        handler(wrap);
    }
}

/// Loads the window of text lines again, starting at `line` (after a change
/// of what the rows hold, such as wrapping or syntax colours).
pub(super) fn reload_text_at(inner: &Rc<Inner>, line: u64) {
    let _ = replace_operation_cancel(inner);
    inner.busy.set(false);
    inner.text_end_pending.set(false);
    clear_rows(inner);
    inner.first_line.set(line);
    inner.next_line.set(line);
    inner.partial_indexed_bytes.set(None);
    request_lines(inner, line, false);
    inner.text_view.vadjustment().set_value(0.0);
}

/// Loads the text rows again at the line now on top, if any are shown.
pub(super) fn reload_text(inner: &Rc<Inner>) {
    if super::plugin::shows_text(inner)
        && inner.file.borrow().is_some()
        && inner.store.n_items() > 0
    {
        let line = top_visible_line(&inner.list, &inner.text_view)
            .unwrap_or_else(|| inner.first_line.get());
        reload_text_at(inner, line);
    }
}

/// Loads the text with the line `line` on top, and makes its start the place
/// that searching and the other views go on from.
fn show_line(inner: &Rc<Inner>, line: u64) {
    let offset = inner
        .file
        .borrow()
        .as_ref()
        .and_then(|file| file.read_lines(line, 1, &CancelToken::default()).ok())
        .and_then(|lines| lines.first().map(|line| line.offset));
    if let Some(offset) = offset {
        inner.current_offset.set(offset);
        inner.offset.set_text(&format!("0x{offset:X}"));
    }
    reload_text_at(inner, line);
    update_lines_status(inner);
}

/// The logical line (0-based) shown at the top of the text view. Row labels
/// start with their right-aligned line number.
pub(crate) fn top_visible_line(list: &gtk::ListView, scroll: &gtk::ScrolledWindow) -> Option<u64> {
    let mut best: Option<(f64, u64)> = None;
    let mut child = list.first_child();
    while let Some(row) = child {
        child = row.next_sibling();
        let Some(label) = row
            .first_child()
            .and_then(|content| content.first_child())
            .and_downcast::<gtk::Label>()
        else {
            continue;
        };
        // Rows the list keeps for recycling are not mapped. The bounds are
        // taken in the scrolled window, whose top edge is the top of the view.
        if !row.is_mapped() {
            continue;
        }
        let Some(bounds) = row.compute_bounds(scroll) else {
            continue;
        };
        let (top, bottom) = (
            f64::from(bounds.y()),
            f64::from(bounds.y() + bounds.height()),
        );
        let Some(number) = label
            .widget_name()
            .strip_prefix("viewer-line-")
            .and_then(|digits| digits.parse::<u64>().ok())
            .and_then(|number| number.checked_sub(1))
        else {
            continue;
        };
        if bottom > 1.0 && best.is_none_or(|(best_top, _)| top < best_top) {
            best = Some((top, number));
        }
    }
    best.map(|(_, number)| number)
}

pub(super) fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button
}

/// Rows of 16 bytes that fit in the hex view (a partly visible row counts).
pub(super) fn hex_visible_rows(inner: &Rc<Inner>) -> u64 {
    let height = inner.hex_scroll.height();
    if height <= 0 {
        return 24;
    }
    let (_, line) = inner.hex_view.create_pango_layout(Some("0")).pixel_size();
    let line = i64::from(line.max(1));
    u64::try_from((i64::from(height) + line - 1) / line)
        .unwrap_or(1)
        .max(1)
}

/// Offset of the first byte of the last full page of the hex view.
pub(super) fn hex_max_top(len: u64, rows: u64) -> u64 {
    let total_rows = len.div_ceil(16).max(1);
    total_rows.saturating_sub(rows).saturating_mul(16)
}

/// Shows the hex rows starting at byte `top`: updates the scrollbar to span the
/// whole file and renders only the visible rows. `user` marks scrolling by the
/// user (keys, wheel, scrollbar), which also becomes the current offset.
pub(super) fn hex_set_top(inner: &Rc<Inner>, top: u64, user: bool) {
    let Some(file) = inner.file.borrow().as_ref().cloned() else {
        return;
    };
    let rows = hex_visible_rows(inner);
    inner.hex_rows.set(rows);
    // Scrolling stops at the last full page; an explicit jump may show any byte.
    let top = if user {
        top.min(hex_max_top(file.len(), rows))
    } else {
        top.min(file.len().saturating_sub(1))
    };
    inner.hex_top.set(top);
    let was_guarded = inner.hex_guard.replace(true);
    let adjustment = &inner.hex_adj;
    #[allow(clippy::cast_precision_loss)] // Scrollbar positions only need display precision.
    {
        adjustment.set_upper(file.len().div_ceil(16).max(1) as f64);
        adjustment.set_page_size(rows as f64);
        adjustment.set_page_increment(rows.saturating_sub(1).max(1) as f64);
        adjustment.set_value(top as f64 / 16.0);
    }
    inner.hex_guard.set(was_guarded);
    let bytes = file
        .read_bytes(
            top,
            usize::try_from(rows).unwrap_or(1) * 16,
            &CancelToken::default(),
        )
        .unwrap_or_else(|error| {
            inner
                .status
                // Translators: {error} is the reason the bytes could not be read.
                .set_text(&gettext("Cannot read bytes: {error}").fill(&[("error", &error)]));
            Vec::new()
        });
    let buffer = inner.hex_view.buffer();
    buffer.set_text(&format_hex(top, &bytes));
    let target = inner
        .last_match
        .borrow()
        .as_ref()
        .filter(|(_, mode, _)| *mode == ViewerMode::Hex)
        .map(|(_, _, position)| *position)
        .filter(|position| position.checked_sub(top).is_some_and(|d| d < rows * 16));
    if let Some(position) = target {
        let delta = position - top;
        let (row, column) = (
            i32::try_from(delta / 16).unwrap_or(0),
            i32::try_from(delta % 16).unwrap_or(0),
        );
        if let (Some(start), Some(end)) = (
            buffer.iter_at_line_offset(row, 18 + 3 * column),
            buffer.iter_at_line_offset(row, 20 + 3 * column),
        ) {
            buffer.select_range(&start, &end);
        }
    }
    super::selection::redraw(inner);
    if user {
        inner.current_offset.set(top);
        inner.offset.set_text(&format!("0x{top:X}"));
    }
    // Translators: viewer status; {path} is the file, {offset} and {length} are
    // hexadecimal numbers such as "0x1F4".
    inner
        .status
        .set_text(&gettext("{path} — offset {offset} of {length}").fill(&[
            ("path", &shown_name(inner)),
            ("offset", &format!("0x{top:X}")),
            ("length", &format!("0x{:X}", file.len())),
        ]));
}

/// Moves the hex view so `offset` is on its first row.
pub(super) fn hex_goto(inner: &Rc<Inner>, offset: u64) {
    hex_set_top(inner, offset, false);
}

/// Scrolls the hex view by `rows` rows (negative: up).
pub(super) fn hex_scroll_rows(inner: &Rc<Inner>, rows: i64) {
    let top = inner.hex_top.get();
    let delta = rows.unsigned_abs().saturating_mul(16);
    let top = if rows < 0 {
        top.saturating_sub(delta)
    } else {
        top.saturating_add(delta)
    };
    hex_set_top(inner, top, true);
}

pub(super) fn request_image(inner: &Rc<Inner>) {
    if inner.image.paintable().is_some() {
        // Rendering a drawing for the scale may have been given up when
        // another mode was chosen.
        refine_drawing(inner);
        return;
    }
    let path = inner.path.clone();
    let name = inner.name.clone();
    let sender = inner.sender.clone();
    let (cancel, generation) = replace_operation_cancel(inner);
    if let Err(error) = thread::Builder::new()
        .name("viewer-image".into())
        .spawn(move || {
            let result = load_image(path, name.as_os_str(), &cancel);
            if !cancel.is_cancelled() {
                let _ = sender.send((generation, Event::Image(result)));
            }
        })
    {
        inner.busy.set(false);
        inner
            .status
            // Translators: {error} is the reason the operation could not start.
            .set_text(&gettext("Cannot start image reader: {error}").fill(&[("error", &error)]));
    }
}

/// Held while an image is decoded, one at a time: stepping quickly through
/// large photos must not decode them all at once. A test holds it to keep an
/// image from arriving.
pub(crate) static DECODING: Mutex<()> = Mutex::new(());

/// The same for drawings, which can take any time to render: they never keep
/// other images waiting.
static DRAWING: Mutex<()> = Mutex::new(());

/// Reads and decodes the image, on the worker thread: a large photo takes
/// long enough to freeze the window.
pub(super) fn load_image(
    path: PathBuf,
    name: &OsStr,
    cancel: &CancelToken,
) -> Result<Picture, LoadError> {
    let bytes = read_image(path, cancel).map_err(|error| LoadError::Failed(error.to_string()))?;
    let drawing = image::recognise(&bytes, name) == Some(PictureFormat::Svg);
    let _one = if drawing { &DRAWING } else { &DECODING }
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    // Left behind while waiting: nobody takes the result.
    if cancel.is_cancelled() {
        return Err(LoadError::Cancelled);
    }
    pictures::load(bytes, name, cancel)
}

/// Renders a drawing again when it is shown at another scale than it was
/// rendered for, a moment after the last change of the scale. Until then the
/// pixels there are are scaled.
pub(super) fn refine_drawing(inner: &Rc<Inner>) {
    let (Some(drawing), Some((width, height))) =
        (inner.drawing.borrow().clone(), inner.image_size.get())
    else {
        return;
    };
    if let Some(waiting) = inner.redraw.take() {
        waiting.remove();
    }
    let zoom = inner.image_zoom.get() * f64::from(inner.image.scale_factor());
    let size = pictures::drawing_size(f64::from(width) * zoom, f64::from(height) * zoom);
    inner.redraw_cancel.borrow().cancel();
    if size == inner.drawn.get() || inner.closed.get() {
        return;
    }
    let weak = Rc::downgrade(inner);
    let source = glib::timeout_add_local_once(REDRAW_DELAY, move || {
        let Some(inner) = weak.upgrade() else { return };
        inner.redraw.take();
        let cancel = CancelToken::default();
        inner.redraw_cancel.replace(cancel.clone());
        let sender = inner.sender.clone();
        let generation = inner.generation.get();
        // Without a thread the drawing stays as it is.
        let _ = thread::Builder::new()
            .name("viewer-drawing".into())
            .spawn(move || {
                let _one = DRAWING.lock().unwrap_or_else(PoisonError::into_inner);
                if cancel.is_cancelled() {
                    return;
                }
                if let Ok(texture) = drawing.render(size)
                    && !cancel.is_cancelled()
                {
                    let _ = sender.send((generation, Event::Drawn(size, texture)));
                }
            });
    });
    inner.redraw.replace(Some(source));
}

pub(super) fn read_image(path: PathBuf, cancel: &CancelToken) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    if length > MAX_IMAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            gettext("image preview is limited to 64 MiB"),
        ));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(length).unwrap_or(0));
    let mut chunk = [0; 16 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                gettext("image load cancelled"),
            ));
        }
        let read = file.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        if u64::try_from(bytes.len().saturating_add(read)).unwrap_or(u64::MAX) > MAX_IMAGE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                gettext("image preview is limited to 64 MiB"),
            ));
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    Ok(bytes)
}

pub(super) fn format_hex(offset: u64, bytes: &[u8]) -> String {
    let mut output = String::new();
    for (row, chunk) in bytes.chunks(16).enumerate() {
        use std::fmt::Write as _;
        let row_offset = offset + (row * 16) as u64;
        let _ = write!(output, "{row_offset:016X}  ");
        for index in 0..16 {
            if let Some(byte) = chunk.get(index) {
                let _ = write!(output, "{byte:02X} ");
            } else {
                output.push_str("   ");
            }
        }
        output.push(' ');
        for &byte in chunk {
            output.push(if byte.is_ascii_graphic() || byte == b' ' {
                char::from(byte)
            } else {
                '.'
            });
        }
        output.push('\n');
    }
    output
}

pub(super) enum ImageControl {
    ZoomOut,
    Fit,
    ZoomIn,
    Rotate,
}

pub(super) fn connect_image_control(
    button: &gtk::Button,
    inner: &Rc<Inner>,
    control: ImageControl,
) {
    let inner = Rc::downgrade(inner);
    button.connect_clicked(move |_| {
        let Some(inner) = inner.upgrade() else {
            return;
        };
        match control {
            ImageControl::ZoomOut => {
                inner.image_fit.set(false);
                inner
                    .image_zoom
                    .set((inner.image_zoom.get() / 1.25).max(0.1));
            }
            ImageControl::ZoomIn => {
                inner.image_fit.set(false);
                inner
                    .image_zoom
                    .set((inner.image_zoom.get() * 1.25).min(8.0));
            }
            ImageControl::Fit => toggle_image_fit(&inner),
            ImageControl::Rotate => {
                inner
                    .image_rotation
                    .set((inner.image_rotation.get() + 90) % 360);
            }
        }
        apply_image_transform(&inner);
    });
}

/// Fit to the window, or (when it already fits) show the image 1:1.
pub(super) fn toggle_image_fit(inner: &Rc<Inner>) {
    let fit = !inner.image_fit.get();
    inner.image_fit.set(fit);
    if !fit {
        inner.image_zoom.set(1.0);
    }
    apply_image_transform(inner);
}

/// The zoom that shows the whole image in the visible part of the scrolled
/// window (at most 100%), or `None` while the view has no size yet.
pub(super) fn fit_zoom(inner: &Rc<Inner>) -> Option<f64> {
    let (width, height) = inner.image_size.get()?;
    let (width, height) = if inner.image_rotation.get() % 180 == 90 {
        (height, width)
    } else {
        (width, height)
    };
    let available_width = inner.image_scroll.hadjustment().page_size();
    let available_height = inner.image_scroll.vadjustment().page_size();
    if available_width < 1.0 || available_height < 1.0 {
        return None;
    }
    Some(
        (available_width / f64::from(width.max(1)))
            .min(available_height / f64::from(height.max(1)))
            .min(1.0),
    )
}

#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)] // GTK sizes are integral and transforms use f32.
pub(super) fn apply_image_transform(inner: &Rc<Inner>) {
    let Some((width, height)) = inner.image_size.get() else {
        return;
    };
    if inner.image_fit.get()
        && let Some(zoom) = fit_zoom(inner)
    {
        inner.image_zoom.set(zoom);
    }
    let zoom = inner.image_zoom.get();
    let rotation = inner.image_rotation.get();
    let scaled_width = (f64::from(width) * zoom).round().max(1.0) as i32;
    let scaled_height = (f64::from(height) * zoom).round().max(1.0) as i32;
    inner.image.set_size_request(scaled_width, scaled_height);
    let (bounds_width, bounds_height, mut x, mut y) = match rotation {
        90 => (scaled_height, scaled_width, scaled_height, 0),
        180 => (scaled_width, scaled_height, scaled_width, scaled_height),
        270 => (scaled_height, scaled_width, 0, scaled_width),
        _ => (scaled_width, scaled_height, 0, 0),
    };
    inner
        .image_fixed
        .set_size_request(bounds_width, bounds_height);
    // Centre an image that is smaller than the view in that direction.
    let gap = |page: f64, size: i32| ((page - f64::from(size)) / 2.0).floor().max(0.0) as i32;
    x += gap(inner.image_scroll.hadjustment().page_size(), bounds_width);
    y += gap(inner.image_scroll.vadjustment().page_size(), bounds_height);
    if let Some(manager) = inner.image_fixed.layout_manager()
        && let Ok(layout_child) = manager
            .layout_child(&inner.image)
            .downcast::<gtk::FixedLayoutChild>()
    {
        let transform = gtk::gsk::Transform::new()
            .translate(&gtk::graphene::Point::new(x as f32, y as f32))
            .rotate(f32::from(rotation));
        layout_child.set_transform(&transform);
    }
    refine_drawing(inner);
}

/// Shows the metadata of the viewed file: of the local file, or of the member
/// of an archive or remote place, read through its VFS.
pub(super) fn show_metadata(inner: &Inner) {
    match &inner.member {
        Some(member) => {
            inner
                .metadata
                .show_member(&member.location, member.known.clone(), member.vfs.clone());
        }
        None => inner.metadata.show_file(&inner.path),
    }
}

/// The viewed file as the status line names it: its path or location, and for
/// a member longer than the preview limit the part that is shown.
pub(super) fn shown_name(inner: &Inner) -> String {
    let cut_at = inner.member.as_ref().and_then(|member| member.cut_at);
    if let Some(name) = super::unpacked::name(inner, cut_at) {
        return name;
    }
    match cut_at {
        // Translators: viewer status; {path} is the viewed file, {size} the
        // part of it that was read, such as "10 MiB": the rest is not shown.
        Some(size) => gettext("{path} (first {size} only)").fill(&[
            ("path", &inner.shown),
            ("size", &crate::appearance::size_format::format(size)),
        ]),
        None => inner.shown.clone(),
    }
}
