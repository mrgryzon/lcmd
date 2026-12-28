//! Reusable GTK viewer widget backed by `lcmd_core::viewer::ViewerFile`.
//!
//! The widget owns no window and can be embedded in a viewer window or quick
//! view. The standalone viewer has full controls; quick view keeps only mode
//! and page navigation. A horizontal scrollbar accommodates narrow panes.

mod controls;
mod formatted;
mod immersive;
mod loading;
mod modes;
mod plugin;
mod preview;
pub(crate) mod select_input;
pub(crate) mod selection;
mod speech;
mod syntax;
use self::syntax::{apply_syntax, refresh_palette, set_syntax_choice};
#[cfg(test)]
#[path = "tests/unit_tests.rs"]
mod tests;
mod text;
mod unpacked;
mod watch;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::viewer::SpooledFile;
use lcmd_core::viewer::format::{FormatKind, FormatReport};
use lcmd_core::viewer::markdown::Document;
use lcmd_core::viewer::selection::Selection;
use lcmd_core::viewer::syntax::{Language, Span};
use lcmd_core::viewer::{ViewerFile, ViewerLine};
use lcmd_core::{CancelToken, Entry, Location, Vfs};

pub(crate) use self::controls::is_close_key;
use self::controls::{
    connect_go_to, connect_keys, connect_mode_button, connect_scrolling, connect_search_backwards,
    connect_search_button, focus_content, go_to_entry_offset, root_focus, root_focus_is_editable,
    show_page,
};
use self::loading::{add_match_attributes, split_row, start_open, start_polling};
pub(crate) use self::modes::DECODING;
#[cfg(test)]
pub(crate) use self::modes::top_visible_line;
use self::modes::{
    ImageControl, apply_image_transform, apply_wrap, connect_image_control, hex_goto,
    hex_scroll_rows, hex_set_top, hex_visible_rows, icon_button, mark_mode, pick_mode, reload_text,
    set_mode, toggle_image_fit,
};
use self::syntax::SyntaxChoice;
#[cfg(test)]
pub(crate) use self::syntax::palette_color;
use self::text::{
    clear_rows, drop_last_line, format_lines, go_to_offset, notify_ready, page_lines,
    perform_search, replace_operation_cancel, request_lines, request_lines_before, rows_append,
    rows_prepend, rows_remove_back, rows_remove_front, scroll_text_to_end_later,
    update_lines_status, window_pages,
};
use crate::i18n::{gettext, pgettext};
use crate::viewer::document_view::DocumentView;
use crate::viewer::pictures::{Drawing, LoadError, Picture};
use crate::viewer::view_memory::ViewMemory;

const PAGE_LINES: u32 = 300;
/// Wrapped rows are laid out at the full width and can be very tall, and GTK
/// lays out every row of the list: a smaller window keeps wrapping fast. A
/// wrapped page is also capped by text volume (`WRAP_PAGE_BYTES`), and long
/// lines are split into rows of at most `WRAP_CHUNK_BYTES`.
const WRAPPED_PAGE_LINES: u32 = 20;
/// Marks a continuation row of a wrapped line (see [`format_lines`]).
const CONTINUATION: char = '\u{1}';
/// Width of the line-number gutter.
const NUMBER_WIDTH: usize = 8;
const POLL_INTERVAL: Duration = Duration::from_millis(40);
/// Width of the sentence shown in place of an image, for the default text size.
const ERROR_WIDTH: i32 = 480;
const MAX_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
/// Encodings offered by the toolbar menu; the first entry means auto-detect.
const ENCODINGS: &[&str] = &[
    "Auto-detect",
    "UTF-8",
    "UTF-16LE",
    "UTF-16BE",
    "windows-1250",
    "windows-1251",
    "windows-1252",
    "ISO-8859-2",
    "ISO-8859-15",
    "KOI8-R",
    "IBM866",
    "Shift_JIS",
    "EUC-JP",
    "GBK",
    "Big5",
    "EUC-KR",
];

/// Rendering mode for [`ViewerWidget`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewerMode {
    #[default]
    Text,
    Hex,
    /// The file as it is meant to look: a picture, a rendered document.
    Preview,
    Metadata,
    /// The text re-indented (JSON, JSONC, XML), as a file of its own.
    Formatted,
    /// A view of a viewer plugin, by its number among those for the file.
    Plugin(u8),
}

impl ViewerMode {
    /// Whether the mode shows lines of text (the text page of the stack).
    #[must_use]
    pub fn is_text(self) -> bool {
        matches!(self, ViewerMode::Text | ViewerMode::Formatted)
    }
}

/// The formatted text of the file: a viewer file of its own (UTF-8, in a
/// temporary file) that the text view reads in the Formatted mode.
struct Formatted {
    kind: FormatKind,
    file: Arc<ViewerFile>,
    report: FormatReport,
}

/// What the first bytes of a file say about it.
#[derive(Clone)]
struct Found {
    /// The file as it was when it was opened (none: it is not watched).
    stamp: Option<watch::Stamp>,
    /// The paths to watch for changes of it.
    watch: Vec<std::path::PathBuf>,
    /// The view the content asks for.
    mode: ViewerMode,
    /// It can be shown as an image.
    picture: bool,
    /// A certificate or key, which the preview only describes.
    certificate: bool,
    /// The views of plugins for it.
    plugins: Vec<lcmd_core::plugin_viewer::Provider>,
    /// The compression of a single compressed file, to be unpacked.
    compressed: Option<lcmd_core::vfs::archive::Codec>,
}

enum Event {
    Open(Result<(Arc<ViewerFile>, Found, Option<&'static Language>), String>),
    /// The content of a compressed file, after `Open`.
    Unpacked(Box<unpacked::Opened>),
    Lines(Result<LinesPage, String>),
    LinesBefore(Result<LinesPage, String>),
    /// The match and, when the search went round the file, whether backwards.
    Search(
        String,
        ViewerMode,
        Result<Option<(u64, Option<bool>)>, String>,
    ),
    GoTo(Result<Option<u64>, String>),
    Image(Result<Picture, LoadError>),
    /// A drawing rendered for this size in pixels, for the scale it is shown at.
    Drawn((i32, i32), gtk::gdk::Texture),
    Format(Result<(Arc<ViewerFile>, FormatKind, FormatReport), String>),
    Document(Result<Document, String>),
    /// What the plugin of the view with this number sent.
    Plugin(u8, Result<plugin::Answer, String>),
}

struct LinesPage {
    start: u64,
    indexed_bytes: u64,
    lines: Vec<ViewerLine>,
    /// The line start the page was requested at (a page for the end of the
    /// file or for scrolling up starts later when its lines were trimmed).
    requested: u64,
    /// Where the requested offset lies in the page, when asked for.
    target: Option<Target>,
}

/// The row of a page holding a byte offset and, for a search match, the
/// match's start and end byte in that row's text.
struct Target {
    row: u32,
    range: Option<(u32, u32)>,
}

/// Row index (in the store), start and end byte (in the row's text) of a search match.
type Highlight = (u32, u32, u32);

/// One loaded request of lines in the store: wrapped lines take several rows.
#[derive(Clone, Copy)]
struct PageInfo {
    lines: u64,
    rows: u32,
    /// Rows of the last line, removed when that line was only partly indexed.
    last_line_rows: u32,
}

type WrapHandler = Rc<dyn Fn(bool)>;

/// A file that is not on the local disk (a member of an archive or disk
/// image, a remote file): the viewer reads a temporary copy of it, and
/// everything that depends on the file's identity uses `location`.
pub struct MemberSource {
    /// The copy (removed when the viewer closes) and whether it is cut short.
    pub copy: SpooledFile,
    pub location: Location,
    /// The member's entry, when the caller has it (else read through `vfs`).
    pub known: Option<Entry>,
    /// Reads the member again for its metadata.
    pub vfs: Arc<dyn Vfs>,
}

/// What a viewer of a [`MemberSource`] keeps of it besides the copy.
struct MemberInfo {
    location: Location,
    known: Option<Entry>,
    vfs: Arc<dyn Vfs>,
    /// Length of the copy when the member is longer than the preview limit.
    cut_at: Option<u64>,
}

/// Whether the status line holds the position that a search or Go to reached,
/// which the pages loaded for it must not replace with the line count.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Position {
    /// Nothing is held: a loaded page shows the line count.
    #[default]
    Released,
    /// Held: pages that load now are the jump's own.
    Held,
    /// Held, but the user has scrolled since: a further page releases it.
    Scrolled,
}

struct Inner {
    /// The file that is read: the local file, or the temporary copy of a member.
    path: PathBuf,
    /// The name of the file as the user knows it (the member's name): syntax
    /// detection and the other decisions by name use it, not the copy's name.
    name: PathBuf,
    /// The file as shown in the status line (the full path or location).
    shown: String,
    member: Option<MemberInfo>,
    /// The temporary copy of a member, removed when the viewer closes.
    spooled: RefCell<Option<SpooledFile>>,
    file: RefCell<Option<Arc<ViewerFile>>>,
    /// The content of a compressed file, which the text views show.
    unpacked: RefCell<Option<unpacked::Unpacked>>,
    /// Why a compressed file could not be unpacked at all.
    unpack_error: RefCell<Option<String>>,
    /// The most that is unpacked of a compressed file, in bytes.
    unpack_limit: Cell<u64>,
    /// The formatted text, once made for the current `format_kind`.
    formatted: RefCell<Option<Formatted>>,
    /// What the file can be reformatted as (from its syntax); none: no
    /// Formatted mode.
    format_kind: Cell<Option<FormatKind>>,
    store: gtk::StringList,
    /// The syntax spans of each row of `store`, in step with it.
    row_spans: Rc<RefCell<VecDeque<Rc<[Span]>>>>,
    /// The line of each row of `store` and the byte of it the row starts at.
    row_places: Rc<RefCell<VecDeque<(u64, usize)>>>,
    /// The colours of the token kinds in the current style.
    palette: Rc<RefCell<syntax::Palette>>,
    /// Colour the text by syntax (the `viewer.highlight_syntax` setting) and the
    /// size above which an automatically detected syntax is not used.
    syntax_enabled: Cell<bool>,
    syntax_limit: Cell<u64>,
    /// What the user chose in the Syntax list, and what detection found.
    syntax_choice: Cell<SyntaxChoice>,
    syntax_detected: Cell<Option<&'static Language>>,
    syntax_list: gtk::DropDown,
    /// Set while the code (not the user) changes the Syntax list.
    syntax_guard: Cell<bool>,
    highlight: Rc<Cell<Option<Highlight>>>,
    pages: RefCell<VecDeque<PageInfo>>,
    /// The next loaded page continues the last one (its last line was re-read).
    merge_next: Cell<bool>,
    stack: gtk::Stack,
    text_view: gtk::ScrolledWindow,
    hex_view: gtk::TextView,
    hex_scroll: gtk::ScrolledWindow,
    hex_adj: gtk::Adjustment,
    /// Byte offset of the first row shown by the (virtual) hex view.
    hex_top: Cell<u64>,
    /// Rows the hex view last rendered.
    hex_rows: Cell<u64>,
    /// Set while the code (not the user) moves the hex scrollbar.
    hex_guard: Cell<bool>,
    wheel_remainder: Cell<f64>,
    /// After a jump to the end of a text file: scroll to the bottom once loaded.
    text_end_pending: Cell<bool>,
    position: Cell<Position>,
    mode_buttons: [gtk::ToggleButton; 5],
    plugins: plugin::Plugins,
    metadata: crate::viewer::metadata_view::MetadataView,
    list: gtk::ListView,
    /// Wrap long lines of the text view (otherwise it scrolls sideways).
    wrap: Rc<Cell<bool>>,
    wrap_button: gtk::ToggleButton,
    /// Told when the user toggles wrapping (to remember the choice).
    wrap_handler: RefCell<Option<WrapHandler>>,
    /// The full viewer (not the quick-view preview, which must not take focus).
    full: bool,
    search_bar: gtk::SearchBar,
    options: gtk::MenuButton,
    image_scroll: gtk::ScrolledWindow,
    image_fixed: gtk::Fixed,
    image: gtk::Picture,
    status: gtk::Label,
    search: gtk::Entry,
    offset: gtk::Entry,
    sender: mpsc::Sender<(u64, Event)>,
    receiver: RefCell<mpsc::Receiver<(u64, Event)>>,
    mode: Cell<ViewerMode>,
    /// The bytes are shown only because the image could not be: not a choice
    /// to keep for the next file.
    fallback: Cell<bool>,
    /// A mode the user had chosen in the previous file: used instead of the
    /// one found from the content, once, when the file has opened.
    preferred_mode: Cell<Option<ViewerMode>>,
    /// The views remembered per file type (none: a viewer on its own).
    memory: RefCell<Option<ViewMemory>>,
    /// The view the file opens with when none is remembered for its type.
    normal_mode: Cell<ViewerMode>,
    /// The view of lcmd's own shown when that of a plugin fails.
    fallback_mode: Cell<ViewerMode>,
    /// The file can be shown as an image.
    picture: Cell<bool>,
    /// What the Preview mode can show of the file.
    preview_kind: Cell<Option<preview::PreviewKind>>,
    /// The rendered view of a document.
    document: DocumentView,
    /// The source line to show on top once the document is read.
    document_line: Cell<u64>,
    /// The line to show on top once the formatted text is made.
    format_line: Cell<u64>,
    /// Watches a local file for changes.
    watch: watch::Watch,
    /// The mode shown is the remembered one: not chosen for this file, so not
    /// carried to the next.
    from_memory: Cell<bool>,
    /// The file is opened again as text, in an encoding the user chose.
    forced_text: Cell<bool>,
    next_line: Cell<u64>,
    first_line: Cell<u64>,
    partial_indexed_bytes: Cell<Option<u64>>,
    requested_line: Cell<Option<u64>>,
    current_offset: Cell<u64>,
    pending_offset: Cell<Option<u64>>,
    last_match: RefCell<Option<(String, ViewerMode, u64)>>,
    /// The last search went on from the other end of the file (`true`:
    /// backwards, from the end); said once its match is shown.
    wrapped: Cell<Option<bool>>,
    generation: Cell<u64>,
    busy: Cell<bool>,
    closed: Cell<bool>,
    open_cancel: RefCell<CancelToken>,
    open_gate: Arc<Mutex<()>>,
    operation_cancel: RefCell<CancelToken>,
    image_zoom: Cell<f64>,
    /// Keep the whole image visible: the zoom follows the size of the view
    /// (never above 100%). Zooming by hand turns it off.
    image_fit: Cell<bool>,
    image_rotation: Cell<u16>,
    image_size: Cell<Option<(i32, i32)>>,
    /// The drawing shown (SVG), the size in pixels it was last rendered at,
    /// and what waits or runs to render it for another scale.
    drawing: RefCell<Option<Drawing>>,
    drawn: Cell<(i32, i32)>,
    redraw: RefCell<Option<glib::SourceId>>,
    redraw_cancel: RefCell<CancelToken>,
    /// Asks the host (window or inline page) to close the viewer.
    close_handler: RefCell<Option<Rc<dyn Fn()>>>,
    /// Only the image is shown (full screen).
    immersive: Cell<bool>,
    /// The image scale to go back to when that ends.
    fit_before_immersive: Cell<bool>,
    /// Why the file cannot be shown, in full screen (there is no status line)
    /// and for an image that nothing here can decode.
    error_label: gtk::Label,
    /// The error page is there for want of a decoder, not for full screen.
    no_decoder: Cell<bool>,
    full_screen: immersive::FullScreenMenu,
    /// The image shown before this one, over the content until this one has
    /// arrived, so that stepping in full screen shows no empty view.
    held: gtk::Picture,
    /// What waits to be said to a screen reader.
    speech: speech::Speech,
    /// What is selected of the document, and where the last click was.
    selection: Cell<Option<Selection>>,
    /// The mouse and keys that move the selection.
    input: select_input::State,
    /// Draws the selection over the content.
    selection_area: gtk::DrawingArea,
    /// Stops the copy of the selection being made.
    copy_cancel: RefCell<CancelToken>,
    /// The context menu of the text.
    text_menu: RefCell<Option<Rc<selection::Menu>>>,
    /// Runs once, when the first content (text, image, metadata or an error)
    /// is on screen.
    ready_handler: RefCell<Option<Box<dyn FnOnce()>>>,
}

/// Embeddable viewer UI for a local file.
///
/// Loading, page reads, offset lookup, and searches run on cancellable worker
/// threads. Call [`widget`](Self::widget) to embed this widget in any GTK
/// container; call [`cancel`](Self::cancel) when its host closes.
pub struct ViewerWidget {
    root: gtk::Box,
    toolbar: gtk::Box,
    /// The part of the toolbar that wraps.
    controls: libadwaita::WrapBox,
    inner: Rc<Inner>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Presentation {
    Full,
    Preview,
}

impl ViewerWidget {
    /// Create a viewer and begin loading `path` asynchronously.
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self::with_presentation(path, None, Presentation::Full)
    }

    /// Create a viewer for a file of an archive, a disk image or a remote
    /// place, from its temporary copy.
    pub fn member(source: MemberSource) -> Self {
        Self::with_presentation(PathBuf::new(), Some(source), Presentation::Full)
    }

    /// Create a compact viewer for a member (see [`member`](Self::member)).
    pub fn member_preview(source: MemberSource) -> Self {
        Self::with_presentation(PathBuf::new(), Some(source), Presentation::Preview)
    }

    /// Create a compact viewer for an embedded preview pane.
    pub fn preview(path: impl AsRef<Path>) -> Self {
        Self::with_presentation(path, None, Presentation::Preview)
    }

    #[allow(clippy::too_many_lines)] // Widget construction and signal wiring are kept together.
    fn with_presentation(
        path: impl AsRef<Path>,
        member: Option<MemberSource>,
        presentation: Presentation,
    ) -> Self {
        let (path, name, shown, member, spooled) = match member {
            None => {
                let path = path.as_ref().to_path_buf();
                let shown = path.display().to_string();
                (path.clone(), path, shown, None, None)
            }
            Some(source) => {
                let path = source.copy.path().to_path_buf();
                let name = lcmd_core::location::location_name(&source.location)
                    .map(PathBuf::from)
                    .unwrap_or_default();
                let cut_at = source
                    .copy
                    .truncated()
                    .then(|| path.metadata().map_or(0, |meta| meta.len()));
                let info = MemberInfo {
                    location: source.location,
                    known: source.known,
                    vfs: source.vfs,
                    cut_at,
                };
                let shown = crate::network::ssh_alias::shown_location(&info.location);
                (path, name, shown, Some(info), Some(source.copy))
            }
        };
        let (sender, receiver) = mpsc::channel();
        let store = gtk::StringList::new(&[]);
        let highlight = Rc::new(Cell::new(None::<Highlight>));
        let row_spans: Rc<RefCell<VecDeque<Rc<[Span]>>>> = Rc::default();
        let row_places: Rc<RefCell<VecDeque<(u64, usize)>>> = Rc::default();
        let palette = Rc::new(RefCell::new(syntax::Palette::read()));
        let wrap = Rc::new(Cell::new(false));
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            // A row is the line number (a fixed gutter, top-aligned) next to the
            // text, so wrapped lines continue under the text, not the number.
            let number = gtk::Label::new(None);
            number.set_xalign(0.0);
            number.set_yalign(0.0);
            number.set_margin_start(8);
            let label = gtk::Label::new(None);
            label.set_xalign(0.0);
            label.set_yalign(0.0);
            label.set_selectable(true);
            // Never ellipsized: an unwrapped label is as wide as its line, which
            // is what gives the list a horizontal scroll range.
            label.set_margin_end(8);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            row.append(&number);
            row.append(&label);
            if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                item.set_child(Some(&row));
            }
        });
        let bound_highlight = highlight.clone();
        let bound_spans = row_spans.clone();
        let bound_places = row_places.clone();
        let bound_palette = palette.clone();
        let bound_wrap = wrap.clone();
        factory.connect_bind(move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let (Some((number, label)), Some(object)) = (
                item.child().and_downcast::<gtk::Box>().and_then(|row| {
                    Some((
                        row.first_child().and_downcast::<gtk::Label>()?,
                        row.last_child().and_downcast::<gtk::Label>()?,
                    ))
                }),
                item.item().and_downcast::<gtk::StringObject>(),
            ) else {
                return;
            };
            label.set_wrap(bound_wrap.get());
            label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            let text = object.string();
            let (prefix, body) = split_row(&text);
            if let Some(continued) = prefix.strip_prefix(CONTINUATION) {
                // A wrapped line's later row: no number, but the row knows it.
                number.set_text(&" ".repeat(NUMBER_WIDTH + 2));
                number.set_widget_name(&format!("viewer-line-{}", continued.trim()));
            } else {
                number.set_text(prefix);
                number.set_widget_name(&format!("viewer-line-{}", prefix.trim()));
            }
            label.set_text(body);
            let at = bound_places.borrow().get(item.position() as usize).copied();
            label.set_widget_name(
                &at.map_or_else(String::new, |(line, base)| selection::place(line, base)),
            );
            // Syntax colours first, then the search match on top of them.
            let matched = bound_highlight
                .get()
                .filter(|(row, _, _)| *row == item.position())
                .map(|(_, start, end)| (start, end));
            let spans = bound_spans.borrow().get(item.position() as usize).cloned();
            if spans.as_ref().is_some_and(|spans| !spans.is_empty()) || matched.is_some() {
                let attributes = gtk::pango::AttrList::new();
                if let Some(spans) = &spans {
                    syntax::syntax_attributes(&attributes, spans, matched, &bound_palette.borrow());
                }
                if let Some((start, end)) = matched {
                    add_match_attributes(&attributes, &label, start, end);
                }
                label.set_attributes(Some(&attributes));
            } else {
                label.set_attributes(None);
            }
        });
        let selection = gtk::NoSelection::new(Some(store.clone()));
        let list = gtk::ListView::new(Some(selection), Some(factory));
        // System monospace unless `appearance.fonts.viewer` says otherwise.
        list.add_css_class(crate::appearance::font_settings::VIEWER_CLASS);
        list.set_single_click_activate(false);
        crate::a11y::name_list(&list, &gettext("File content"));
        let text_view = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&list)
            .build();
        text_view.set_widget_name("viewer-text-scroll");

        let hex_buffer = gtk::TextBuffer::new(None);
        let hex_view = gtk::TextView::builder()
            .buffer(&hex_buffer)
            .editable(false)
            .cursor_visible(false)
            .wrap_mode(gtk::WrapMode::None)
            .build();
        hex_view.add_css_class(crate::appearance::font_settings::VIEWER_CLASS);
        crate::a11y::label(&hex_view, &gettext("Hexadecimal content"));
        // A text view that was hidden while the font changed keeps its old
        // font after it is shown; touching a style class makes it re-resolve.
        hex_view.connect_map(|view| {
            view.add_css_class("font-refresh");
            view.remove_css_class("font-refresh");
        });
        // The hex view shows only the rows that fit; its own scrollbar (below)
        // spans the whole file, so the inner scrolled window scrolls sideways only.
        let hex_scroll = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .vscrollbar_policy(gtk::PolicyType::External)
            .child(&hex_view)
            .build();
        let hex_adj = gtk::Adjustment::new(0.0, 0.0, 1.0, 1.0, 1.0, 1.0);
        let hex_bar = gtk::Scrollbar::new(gtk::Orientation::Vertical, Some(&hex_adj));
        hex_bar.set_widget_name("viewer-hex-scrollbar");
        let hex_page = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        hex_page.append(&hex_scroll);
        hex_page.append(&hex_bar);
        let image = gtk::Picture::new();
        image.set_can_shrink(true);
        image.set_content_fit(gtk::ContentFit::Contain);
        image.set_hexpand(true);
        image.set_vexpand(true);
        let image_fixed = gtk::Fixed::new();
        image_fixed.put(&image, 0.0, 0.0);
        let image_scroll = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&image_fixed)
            .build();
        image_scroll.set_focusable(true);
        image_scroll.set_widget_name("viewer-image-scroll");
        image.set_widget_name("viewer-image");
        let stack = gtk::Stack::new();
        stack.add_named(&text_view, Some("text"));
        stack.add_named(&hex_page, Some("hex"));
        stack.add_named(&image_scroll, Some("image"));
        let metadata = crate::viewer::metadata_view::MetadataView::new();
        stack.add_named(metadata.widget(), Some("metadata"));

        // The document view tells the status line what a link leads to.
        let status_for_links: Rc<RefCell<Option<gtk::Label>>> = Rc::default();
        let document = DocumentView::new(
            member.as_ref().map_or_else(
                || path.parent().map(Path::to_path_buf),
                // Pictures are only read next to local files.
                |_| None,
            ),
            {
                let palette = palette.clone();
                Rc::new(move |attributes, spans| {
                    syntax::syntax_attributes(attributes, spans, None, &palette.borrow());
                })
            },
            {
                let status = status_for_links.clone();
                Box::new(move |text| {
                    if let Some(status) = status.borrow().as_ref() {
                        status.set_text(text);
                    }
                })
            },
        );
        stack.add_named(document.widget(), Some("document"));

        let error_label = gtk::Label::new(None);
        error_label.set_widget_name("viewer-image-error");
        error_label.set_wrap(true);
        error_label.set_justify(gtk::Justification::Center);
        error_label.set_margin_start(24);
        error_label.set_margin_end(24);
        // About 60 characters wide, less in a narrower window. (Centring the
        // label itself would give it the least width that fits its height.)
        let error_width = libadwaita::Clamp::builder()
            .maximum_size(ERROR_WIDTH)
            .tightening_threshold(ERROR_WIDTH)
            .unit(libadwaita::LengthUnit::Sp)
            .child(&error_label)
            .build();
        // It takes the focus for the viewer's keys, and scrolls in a low window.
        let error_page = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .focusable(true)
            .child(&error_width)
            .build();
        error_page.update_relation(&[gtk::accessible::Relation::LabelledBy(&[
            error_label.upcast_ref()
        ])]);
        stack.add_named(&error_page, Some("error"));

        stack.add_named(&plugin::wait_page(), Some(plugin::WAIT_PAGE));
        let plugin_document = DocumentView::new(
            None,
            {
                let palette = palette.clone();
                Rc::new(move |attributes, spans| {
                    syntax::syntax_attributes(attributes, spans, None, &palette.borrow());
                })
            },
            {
                let status = status_for_links.clone();
                Box::new(move |text| {
                    if let Some(status) = status.borrow().as_ref() {
                        status.set_text(text);
                    }
                })
            },
        );
        stack.add_named(plugin_document.widget(), Some(plugin::DOCUMENT_PAGE));
        let plugin_table = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .build();
        plugin_table.set_widget_name("viewer-plugin-scroll");
        stack.add_named(&plugin_table, Some(plugin::TABLE_PAGE));

        let held = gtk::Picture::new();
        held.set_widget_name("viewer-image-held");
        held.set_can_shrink(true);
        held.set_content_fit(gtk::ContentFit::ScaleDown);
        held.set_can_target(false);
        held.set_visible(false);

        let search = gtk::Entry::new();
        search.set_placeholder_text(Some(&gettext("Find text or hex bytes")));
        search.set_primary_icon_name(Some("edit-find-symbolic"));
        search.set_width_chars(20);
        search.set_max_width_chars(40);
        search.set_hexpand(true);
        let offset = gtk::Entry::new();
        offset.set_placeholder_text(Some(&gettext("Go to offset (decimal or 0x…)")));
        offset.set_width_chars(24);
        let status = gtk::Label::new(Some(&gettext("Loading…")));
        status.set_widget_name("viewer-status");
        status.set_xalign(0.0);
        status.set_ellipsize(gtk::pango::EllipsizeMode::End);
        status.set_margin_start(8);
        status.set_margin_end(8);
        status.set_margin_top(2);
        status.set_margin_bottom(2);
        status.add_css_class("dim-label");
        status.add_css_class("caption");
        status_for_links.replace(Some(status.clone()));

        // One slim toolbar: the Text/Hex/Image modes, image controls, and (full
        // viewer only) a search toggle and a go-to/encoding menu. What does not
        // fit a narrow window or quick view wraps onto further lines.
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        toolbar.set_margin_top(3);
        toolbar.set_margin_bottom(3);
        toolbar.set_margin_start(6);
        toolbar.set_margin_end(6);
        let controls = libadwaita::WrapBox::new();
        controls.set_child_spacing(6);
        controls.set_line_spacing(3);
        controls.set_hexpand(true);
        toolbar.append(&controls);
        let mode_buttons = [
            (
                pgettext("viewer mode", "Text"),
                gettext("Text view (1)"),
                "viewer-mode-text",
            ),
            (
                pgettext("viewer mode", "Hex"),
                gettext("Hex view (2)"),
                "viewer-mode-hex",
            ),
            (
                pgettext("viewer mode", "Preview"),
                gettext("Preview (3)"),
                "viewer-mode-preview",
            ),
            (
                pgettext("viewer mode", "Metadata"),
                gettext("Metadata view (4)"),
                "viewer-mode-metadata",
            ),
            (
                pgettext("viewer mode", "Formatted"),
                gettext("Formatted view"),
                "viewer-mode-formatted",
            ),
        ]
        .map(|(label, tip, name)| {
            let button = gtk::ToggleButton::with_label(&label);
            button.set_tooltip_text(Some(&tip));
            button.set_widget_name(name);
            button.add_css_class("flat");
            controls.append(&button);
            button
        });
        mode_buttons[1].set_group(Some(&mode_buttons[0]));
        mode_buttons[2].set_group(Some(&mode_buttons[0]));
        mode_buttons[3].set_group(Some(&mode_buttons[0]));
        mode_buttons[4].set_group(Some(&mode_buttons[0]));
        mode_buttons[0].set_active(true);
        // Formatted sits next to Text and shows only for a file that can be
        // reformatted (JSON, JSONC, XML).
        controls.reorder_child_after(&mode_buttons[4], Some(&mode_buttons[0]));
        mode_buttons[4].set_visible(false);
        // Preview shows only for a file that has one.
        mode_buttons[2].set_visible(false);
        // The views of plugins, shown for the files they read.
        let plugin_buttons = plugin::buttons(&mode_buttons[0]);
        for button in &plugin_buttons {
            controls.append(button);
        }
        let wrap_button = gtk::ToggleButton::new();
        wrap_button.set_icon_name("format-justify-left-symbolic");
        wrap_button.set_tooltip_text(Some(&gettext("Wrap lines (W)")));
        wrap_button.set_widget_name("viewer-wrap");
        wrap_button.add_css_class("flat");
        controls.append(&wrap_button);
        // Wrapping applies to the text view only.
        stack
            .bind_property("visible-child-name", &wrap_button, "visible")
            .transform_to(|_, name: Option<String>| Some(name.as_deref() == Some("text")))
            .sync_create()
            .build();

        // The syntax of the text: found from the file, or chosen by hand. Its
        // first entry names what was found; the list is built when a file opens.
        let syntax_list = gtk::DropDown::from_strings(
            &syntax::choice_labels(None, false)
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        );
        syntax_list.set_tooltip_text(Some(&gettext("Syntax highlighting (S)")));
        syntax_list.set_widget_name("viewer-syntax");
        crate::a11y::label(&syntax_list, &gettext("Syntax highlighting"));
        if presentation == Presentation::Full {
            controls.append(&syntax_list);
            // Syntax colours apply to the text view only.
            stack
                .bind_property("visible-child-name", &syntax_list, "visible")
                .transform_to(|_, name: Option<String>| Some(name.as_deref() == Some("text")))
                .sync_create()
                .build();
        }

        let previous = icon_button(
            "go-up-symbolic",
            &gettext("Previous match (Shift+F3, Shift+Enter)"),
        );
        let next = icon_button("go-down-symbolic", &gettext("Next match (F3, Enter)"));
        let go_to = gtk::Button::with_label(&pgettext("button", "Go"));
        let zoom_out = icon_button("zoom-out-symbolic", &gettext("Zoom out"));
        let fit = icon_button(
            "zoom-fit-best-symbolic",
            &gettext("Fit to window or original size (F)"),
        );
        let zoom_in = icon_button("zoom-in-symbolic", &gettext("Zoom in"));
        let rotate = icon_button("object-rotate-right-symbolic", &gettext("Rotate"));
        let image_row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        image_row.add_css_class("linked");
        for button in [&zoom_out, &fit, &zoom_in, &rotate] {
            button.remove_css_class("flat");
            image_row.append(button);
        }
        let full_screen = immersive::FullScreenMenu::new(&image_scroll);
        image_row.append(full_screen.button());
        let encoding_labels: Vec<String> = ENCODINGS
            .iter()
            .enumerate()
            .map(|(index, label)| {
                if index == 0 {
                    gettext("Auto-detect")
                } else {
                    (*label).to_owned()
                }
            })
            .collect();
        let encoding_labels: Vec<&str> = encoding_labels.iter().map(String::as_str).collect();
        let encoding = gtk::DropDown::from_strings(&encoding_labels);
        encoding.set_tooltip_text(Some(&gettext("Text encoding")));
        let search_bar = gtk::SearchBar::new();
        search_bar.set_show_close_button(false);
        let search_toggle = gtk::ToggleButton::new();
        search_toggle.set_icon_name("edit-find-symbolic");
        search_toggle.set_tooltip_text(Some(&gettext("Find (Ctrl+F)")));
        search_toggle.add_css_class("flat");
        let options = gtk::MenuButton::new();
        options.set_icon_name("view-more-symbolic");
        options.set_tooltip_text(Some(&gettext("Go to offset and encoding (Ctrl+G)")));
        options.add_css_class("flat");
        if presentation == Presentation::Full {
            controls.append(&image_row);
            // Search and the menu stay at the right of the first line.
            search_toggle.set_valign(gtk::Align::Start);
            options.set_valign(gtk::Align::Start);
            toolbar.append(&search_toggle);
            toolbar.append(&options);

            let search_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            search_box.append(&search);
            search_box.append(&previous);
            search_box.append(&next);
            search_bar.set_child(Some(&search_box));
            search_toggle
                .bind_property("active", &search_bar, "search-mode-enabled")
                .bidirectional()
                .sync_create()
                .build();

            let goto_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            goto_row.append(&offset);
            goto_row.append(&go_to);
            let encoding_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let encoding_label = gtk::Label::new(Some(&gettext("Encoding")));
            encoding_label.set_xalign(0.0);
            encoding_label.set_hexpand(true);
            encoding_row.append(&encoding_label);
            encoding_row.append(&encoding);
            let heading = gtk::Label::new(Some(&gettext("Go to offset")));
            heading.set_xalign(0.0);
            heading.add_css_class("heading");
            let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
            content.set_margin_top(6);
            content.set_margin_bottom(6);
            content.set_margin_start(6);
            content.set_margin_end(6);
            content.append(&heading);
            content.append(&goto_row);
            content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            content.append(&encoding_row);
            let popover = gtk::Popover::new();
            popover.set_child(Some(&content));
            options.set_popover(Some(&popover));
            // Image and metadata modes have no search, offsets or encodings.
            for widget in [
                search_toggle.clone().upcast::<gtk::Widget>(),
                options.clone().upcast(),
                search_bar.clone().upcast(),
            ] {
                stack
                    .bind_property("visible-child-name", &widget, "visible")
                    .transform_to(|_, name: Option<String>| {
                        Some(!matches!(
                            name.as_deref(),
                            Some(
                                "image"
                                    | "metadata"
                                    | "error"
                                    | plugin::WAIT_PAGE
                                    | plugin::DOCUMENT_PAGE
                                    | plugin::TABLE_PAGE
                            )
                        ))
                    })
                    .sync_create()
                    .build();
            }
            stack
                .bind_property("visible-child-name", &image_row, "visible")
                .transform_to(|_, name: Option<String>| Some(name.as_deref() == Some("image")))
                .sync_create()
                .build();
        }

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.set_vexpand(true);
        stack.set_vexpand(true);
        root.append(&toolbar);
        root.append(&search_bar);
        let watch = watch::Watch::new();
        root.append(&watch.banner);
        let content = gtk::Overlay::new();
        content.set_child(Some(&stack));
        content.add_overlay(&held);
        let selection_area = gtk::DrawingArea::new();
        selection_area.set_widget_name("viewer-selection");
        selection_area.set_can_target(false);
        selection_area.set_accessible_role(gtk::AccessibleRole::Presentation);
        content.add_overlay(&selection_area);
        root.append(&content);
        root.append(&status);
        let inner = Rc::new(Inner {
            path,
            name,
            shown,
            member,
            spooled: RefCell::new(spooled),
            file: RefCell::new(None),
            unpacked: RefCell::new(None),
            unpack_error: RefCell::new(None),
            unpack_limit: Cell::new(10 * 1024 * 1024),
            formatted: RefCell::new(None),
            format_kind: Cell::new(None),
            store,
            row_spans,
            row_places,
            palette,
            syntax_enabled: Cell::new(true),
            syntax_limit: Cell::new(32 * 1024 * 1024),
            syntax_choice: Cell::new(SyntaxChoice::Auto),
            syntax_detected: Cell::new(None),
            syntax_list: syntax_list.clone(),
            syntax_guard: Cell::new(false),
            highlight,
            pages: RefCell::new(VecDeque::new()),
            merge_next: Cell::new(false),
            stack,
            text_view,
            hex_view,
            hex_scroll,
            hex_adj,
            hex_top: Cell::new(0),
            hex_rows: Cell::new(0),
            hex_guard: Cell::new(false),
            wheel_remainder: Cell::new(0.0),
            text_end_pending: Cell::new(false),
            position: Cell::default(),
            mode_buttons: mode_buttons.clone(),
            plugins: plugin::Plugins {
                views: RefCell::default(),
                buttons: plugin_buttons.clone(),
                loaded: RefCell::default(),
                image_from: Cell::new(None),
                document: plugin_document,
                table: plugin_table,
            },
            metadata,
            list,
            wrap,
            wrap_button: wrap_button.clone(),
            wrap_handler: RefCell::new(None),
            full: presentation == Presentation::Full,
            search_bar: search_bar.clone(),
            options: options.clone(),
            image_scroll,
            image_fixed,
            image,
            status,
            search,
            offset,
            sender,
            receiver: RefCell::new(receiver),
            mode: Cell::new(ViewerMode::Text),
            fallback: Cell::new(false),
            preferred_mode: Cell::new(None),
            memory: RefCell::new(None),
            normal_mode: Cell::new(ViewerMode::Text),
            fallback_mode: Cell::new(ViewerMode::Text),
            picture: Cell::new(false),
            preview_kind: Cell::new(None),
            document,
            format_line: Cell::new(0),
            watch,
            document_line: Cell::new(0),
            from_memory: Cell::new(false),
            forced_text: Cell::new(false),
            next_line: Cell::new(0),
            first_line: Cell::new(0),
            partial_indexed_bytes: Cell::new(None),
            requested_line: Cell::new(None),
            current_offset: Cell::new(0),
            pending_offset: Cell::new(None),
            last_match: RefCell::new(None),
            wrapped: Cell::new(None),
            generation: Cell::new(0),
            busy: Cell::new(false),
            closed: Cell::new(false),
            open_cancel: RefCell::new(CancelToken::default()),
            open_gate: Arc::new(Mutex::new(())),
            operation_cancel: RefCell::new(CancelToken::default()),
            image_zoom: Cell::new(1.0),
            image_fit: Cell::new(true),
            image_rotation: Cell::new(0),
            image_size: Cell::new(None),
            drawing: RefCell::new(None),
            drawn: Cell::new((0, 0)),
            redraw: RefCell::new(None),
            redraw_cancel: RefCell::new(CancelToken::default()),
            close_handler: RefCell::new(None),
            immersive: Cell::new(false),
            fit_before_immersive: Cell::new(true),
            error_label,
            no_decoder: Cell::new(false),
            full_screen,
            held,
            speech: speech::Speech::default(),
            selection: Cell::new(None),
            input: select_input::State::default(),
            selection_area,
            copy_cancel: RefCell::new(CancelToken::default()),
            text_menu: RefCell::default(),
            ready_handler: RefCell::new(None),
        });

        {
            let weak = Rc::downgrade(&inner);
            wrap_button.connect_toggled(move |button| {
                if let Some(inner) = weak.upgrade() {
                    apply_wrap(&inner, button.is_active());
                }
            });
        }
        connect_mode_button(&mode_buttons[0], &inner, ViewerMode::Text);
        connect_mode_button(&mode_buttons[1], &inner, ViewerMode::Hex);
        connect_mode_button(&mode_buttons[2], &inner, ViewerMode::Preview);
        connect_mode_button(&mode_buttons[3], &inner, ViewerMode::Metadata);
        connect_mode_button(&mode_buttons[4], &inner, ViewerMode::Formatted);
        for (button, index) in plugin_buttons.iter().zip(0_u8..) {
            connect_mode_button(button, &inner, ViewerMode::Plugin(index));
        }
        connect_search_button(&previous, &inner, true);
        connect_search_button(&next, &inner, false);
        {
            let weak = Rc::downgrade(&inner);
            inner.search.connect_activate(move |_| {
                if let Some(inner) = weak.upgrade() {
                    perform_search(&inner, false);
                }
            });
        }
        connect_search_backwards(&inner);
        connect_go_to(&go_to, &inner);
        {
            let weak = Rc::downgrade(&inner);
            inner.offset.connect_activate(move |_| {
                if let Some(inner) = weak.upgrade() {
                    go_to_entry_offset(&inner);
                }
            });
            let weak = Rc::downgrade(&inner);
            search_bar.connect_search_mode_enabled_notify(move |bar| {
                let Some(inner) = weak.upgrade() else { return };
                if bar.is_search_mode() {
                    let entry = inner.search.clone();
                    glib::idle_add_local_once(move || {
                        entry.grab_focus();
                    });
                } else if root_focus(&inner.search).is_some_and(|focus| {
                    focus == *inner.search.upcast_ref::<gtk::Widget>()
                        || focus.is_ancestor(&inner.search)
                }) {
                    focus_content(&inner);
                }
            });
        }
        if presentation == Presentation::Full {
            // The content has the keyboard focus as soon as the viewer shows.
            let weak = Rc::downgrade(&inner);
            root.connect_map(move |_| {
                if let Some(inner) = weak.upgrade() {
                    focus_content(&inner);
                }
            });
        }
        for adjustment in [
            inner.image_scroll.hadjustment(),
            inner.image_scroll.vadjustment(),
        ] {
            let weak = Rc::downgrade(&inner);
            adjustment.connect_page_size_notify(move |_| {
                // Fitting, or keeping a smaller image centred.
                if let Some(inner) = weak.upgrade() {
                    apply_image_transform(&inner);
                }
            });
        }
        {
            // A drawing is rendered again for a screen of another scale.
            let weak = Rc::downgrade(&inner);
            inner.image.connect_scale_factor_notify(move |_| {
                if let Some(inner) = weak.upgrade() {
                    modes::refine_drawing(&inner);
                }
            });
        }
        connect_image_control(&zoom_out, &inner, ImageControl::ZoomOut);
        connect_image_control(&fit, &inner, ImageControl::Fit);
        connect_image_control(&zoom_in, &inner, ImageControl::ZoomIn);
        connect_image_control(&rotate, &inner, ImageControl::Rotate);
        connect_keys(&root, &inner, presentation);
        selection::connect(&root, &inner);
        connect_scrolling(&inner, &hex_page);
        {
            let weak = Rc::downgrade(&inner);
            encoding.connect_selected_notify(move |dropdown| {
                if let Some(inner) = weak.upgrade() {
                    let label = ENCODINGS
                        .get(dropdown.selected() as usize)
                        .copied()
                        .filter(|label| *label != ENCODINGS[0])
                        .unwrap_or_default();
                    // A rendered document stays one in the chosen encoding.
                    if preview::shows_document(&inner) {
                        inner.preferred_mode.set(Some(ViewerMode::Preview));
                    }
                    start_open(&inner, label.to_owned(), true);
                    speech::jumped(&inner);
                    if let Some(popover) = inner.options.popover() {
                        popover.popdown();
                    }
                }
            });
        }
        {
            let weak = Rc::downgrade(&inner);
            syntax_list.connect_selected_notify(move |list| {
                let Some(inner) = weak.upgrade() else { return };
                if !inner.syntax_guard.get() {
                    set_syntax_choice(&inner, SyntaxChoice::from_index(list.selected()));
                    focus_content(&inner);
                }
            });
            // The colours follow the style (light, dark, accent, contrast).
            let weak = Rc::downgrade(&inner);
            crate::dialogs::script_editor::follow_style(root.upcast_ref(), move || {
                let Some(inner) = weak.upgrade() else {
                    return false;
                };
                refresh_palette(&inner)
            });
        }
        let weak = Rc::downgrade(&inner);
        inner.metadata.set_shown_handler(move || {
            if let Some(inner) = weak.upgrade() {
                notify_ready(&inner);
            }
        });
        if inner.member.is_none() {
            watch::attach(&root, &inner);
        }
        speech::opened(&inner);
        start_open(&inner, String::new(), false);
        start_polling(&inner);

        Self {
            root,
            toolbar,
            controls,
            inner,
        }
    }

    /// The root widget to pack into a window, box, or quick-view container.
    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Let the keyboard close the viewer: `handler` runs on Esc, F10, Q, and
    /// on F3 while no search text is entered. Esc first leaves a focused entry
    /// (clearing the search text) and never fires while a popover is open.
    pub fn set_close_handler(&self, handler: impl Fn() + 'static) {
        self.inner.close_handler.replace(Some(Rc::new(handler)));
    }

    /// Wrap long lines of the text view (`true`) or scroll them sideways.
    /// Keeps the top line in place; the change handler is told of a change.
    pub fn set_wrap_lines(&self, wrap: bool) {
        self.inner.wrap_button.set_active(wrap);
    }

    /// `handler` runs whenever wrapping changes (button, `W` key or
    /// [`set_wrap_lines`](Self::set_wrap_lines)).
    pub fn set_image_fit(&self, fit: bool) {
        self.inner.image_fit.set(fit);
        if !fit {
            self.inner.image_zoom.set(1.0);
        }
        apply_image_transform(&self.inner);
    }

    pub fn set_wrap_handler(&self, handler: impl Fn(bool) + 'static) {
        self.inner.wrap_handler.replace(Some(Rc::new(handler)));
    }

    /// Turns syntax colours on or off (the `viewer.highlight_syntax` setting)
    /// and sets the size above which a file's syntax is not detected
    /// automatically (a syntax chosen by hand is always used).
    pub fn set_syntax_highlighting(&self, enabled: bool, limit_bytes: u64) {
        let changed = self.inner.syntax_enabled.get() != enabled
            || self.inner.syntax_limit.get() != limit_bytes;
        self.inner.syntax_enabled.set(enabled);
        self.inner.syntax_limit.set(limit_bytes);
        if changed {
            apply_syntax(&self.inner, true);
        }
    }

    /// The most that is shown of a compressed file, unpacked
    /// (`archives.max_preview_bytes`). To be set before the file has opened.
    pub fn set_unpack_limit(&self, limit: u64) {
        self.inner.unpack_limit.set(limit);
    }

    /// `handler` runs once, when the first content is on screen (the viewer
    /// is built off-screen and shown by the host at that point).
    pub fn set_ready_handler(&self, handler: impl FnOnce() + 'static) {
        self.inner.ready_handler.replace(Some(Box::new(handler)));
    }

    /// Puts `widget` first in the toolbar (the buttons for the previous and
    /// next file of the host's list).
    pub fn prepend_to_toolbar(&self, widget: &impl IsA<gtk::Widget>) {
        self.controls.prepend(widget);
    }

    /// Whether the mode shown is the user's or the content's, not the bytes
    /// shown in place of a broken image.
    pub fn mode_chosen(&self) -> bool {
        !self.inner.fallback.get() && !self.inner.from_memory.get()
    }

    /// The mode shown now.
    pub fn mode(&self) -> ViewerMode {
        self.inner.mode.get()
    }

    /// Whether a picture is what is shown now.
    pub fn shows_picture(&self) -> bool {
        preview::shows_picture(&self.inner)
    }

    /// Opens in `mode` (Hex, Metadata or Formatted, chosen by hand in the
    /// previous file of a list) instead of the mode found from the content;
    /// Formatted only where the file can be reformatted.
    pub fn set_preferred_mode(&self, mode: ViewerMode) {
        self.inner.preferred_mode.set(Some(mode));
    }

    /// Uses the views remembered per file type, and remembers the ones the
    /// user chooses. To be set before the file has opened, so that no other
    /// view shows first.
    pub(super) fn set_view_memory(&self, memory: ViewMemory) {
        self.inner.memory.replace(Some(memory));
    }

    /// Switches between the Formatted and the Text view of a file that can be
    /// reformatted (the command `viewer.toggle-formatted`); false when it
    /// cannot (the key is then left to others).
    pub fn toggle_formatted(&self) -> bool {
        if self.inner.format_kind.get().is_none() || self.inner.file.borrow().is_none() {
            return false;
        }
        let mode = if self.inner.mode.get() == ViewerMode::Formatted {
            ViewerMode::Text
        } else {
            ViewerMode::Formatted
        };
        pick_mode(&self.inner, mode);
        true
    }

    /// The tooltip of the Formatted button (it names the key of the command).
    pub fn set_formatted_tooltip(&self, tooltip: &str) {
        self.inner.mode_buttons[4].set_tooltip_text(Some(tooltip));
    }

    /// Move the keyboard focus into the text, hex or image area so the
    /// viewer's keys work right after it is shown.
    pub fn focus_content(&self) {
        focus_content(&self.inner);
    }

    /// Removes the selection.
    pub fn clear_selection(&self) {
        selection::clear(&self.inner);
    }

    /// Shows the metadata again (e.g. after a size format change) when that
    /// is the current mode.
    pub fn refresh_metadata(&self) {
        if self.inner.mode.get() == ViewerMode::Metadata {
            modes::show_metadata(&self.inner);
        }
    }

    /// Request cancellation of active work and viewer indexing.
    pub fn cancel(&self) {
        self.inner.closed.set(true);
        self.inner.watch.stop();
        selection::cancel(&self.inner);
        self.inner.metadata.cancel();
        self.inner.document.cancel();
        plugin::cancel(&self.inner);
        // The temporary copy of a member goes away now, not when the last
        // reference to the viewer's state does.
        self.inner.spooled.take();
        self.inner.unpacked.take();
        let _gate = self.inner.open_gate.lock().ok();
        self.inner.open_cancel.borrow().cancel();
        self.inner.operation_cancel.borrow().cancel();
        self.inner.redraw_cancel.borrow().cancel();
        if let Some(waiting) = self.inner.redraw.take() {
            waiting.remove();
        }
        while let Ok((_, event)) = self.inner.receiver.borrow().try_recv() {
            if let Event::Open(Ok((file, ..))) = event {
                file.cancel();
            }
        }
        if let Some(file) = self.inner.file.borrow().as_ref() {
            file.cancel();
        }
        if let Some(formatted) = self.inner.formatted.borrow().as_ref() {
            formatted.file.cancel();
        }
    }
}

impl Drop for ViewerWidget {
    fn drop(&mut self) {
        self.cancel();
    }
}
