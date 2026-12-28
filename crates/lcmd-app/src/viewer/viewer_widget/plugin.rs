//! The views of viewer plugins (`docs/PLUGIN_PROTOCOL.md`, "Viewers"): extra
//! modes next to the built-in ones, named by the plugin. The plugin is asked
//! on a worker thread; the request is cancelled as soon as another view or
//! file is wanted. A picture is shown by the image page, text by the text
//! view, a document by a document view of its own and rows by a table.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, PoisonError};
use std::thread;

use gtk::prelude::*;
use lcmd_core::CancelToken;
use lcmd_core::plugin_viewer::read::{self, Failure, Input, Shown, SpanMap, Subject};
use lcmd_core::plugin_viewer::{MAX_VIEWS, Provider};
use lcmd_core::viewer::{ViewerFile, ViewerLine};

use super::controls::{ScrollKey, scroll_adjustment};
use super::{
    DECODING, Event, Inner, Position, ViewerMode, focus_content, mark_mode, notify_ready,
    replace_operation_cancel, root_focus_is_editable, show_page,
};
use crate::i18n::{Fill, gettext, ngettext};
use crate::viewer::pictures::{self, Picture};

/// The pages of the stack that the plugins' views add.
pub(super) const WAIT_PAGE: &str = "plugin-wait";
pub(super) const DOCUMENT_PAGE: &str = "plugin-document";
pub(super) const TABLE_PAGE: &str = "plugin-table";

/// What a plugin sent, as it is shown.
pub(super) enum Loaded {
    Text {
        file: Arc<ViewerFile>,
        spans: Arc<SpanMap>,
        cut: bool,
    },
    Document {
        cut: bool,
    },
    Table {
        rows: usize,
        cut: bool,
        /// The headings, when the plugin gave them, and the rows, as they are
        /// copied.
        copied: Rc<(Option<String>, Vec<String>)>,
    },
    Picture,
}

/// What the worker sends back.
pub(super) enum Answer {
    Picture(Picture),
    Shown(Box<Shown>),
}

/// The views of the plugins for the file shown.
pub(super) struct Plugins {
    pub(super) views: RefCell<Vec<Provider>>,
    pub(super) buttons: [gtk::ToggleButton; MAX_VIEWS],
    /// What the view with this number shows.
    pub(super) loaded: RefCell<Option<(u8, Loaded)>>,
    /// Whose picture the image page holds: of a view, or lcmd's own.
    pub(super) image_from: Cell<Option<u8>>,
    pub(super) document: crate::viewer::document_view::DocumentView,
    pub(super) table: gtk::ScrolledWindow,
}

/// The buttons of the views, hidden until a file has such a view.
pub(super) fn buttons(group: &gtk::ToggleButton) -> [gtk::ToggleButton; MAX_VIEWS] {
    std::array::from_fn(|index| {
        let button = gtk::ToggleButton::new();
        button.set_widget_name(&format!("viewer-mode-plugin-{index}"));
        button.add_css_class("flat");
        button.set_group(Some(group));
        button.set_visible(false);
        button
    })
}

/// The key of the view with this number, 5 to 7.
fn key_of(index: usize) -> usize {
    index + 5
}

/// The view a key chooses (`5`, `6` and `7`).
pub(super) fn view_of_key(key: gtk::gdk::Key) -> Option<ViewerMode> {
    match key {
        gtk::gdk::Key::_5 => Some(ViewerMode::Plugin(0)),
        gtk::gdk::Key::_6 => Some(ViewerMode::Plugin(1)),
        gtk::gdk::Key::_7 => Some(ViewerMode::Plugin(2)),
        _ => None,
    }
}

pub(super) fn provider(inner: &Inner, index: u8) -> Option<Provider> {
    inner
        .plugins
        .views
        .borrow()
        .get(usize::from(index))
        .cloned()
}

/// Names the buttons for the views of the file.
pub(super) fn set_views(inner: &Inner, views: Vec<Provider>) {
    for (index, button) in inner.plugins.buttons.iter().enumerate() {
        let view = views.get(index);
        button.set_visible(view.is_some());
        if let Some(view) = view {
            let label = gtk::Label::new(Some(&view.name));
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.set_max_width_chars(20);
            button.set_child(Some(&label));
            // Translators: tooltip of a view of a plugin; {name} is what the
            // plugin calls the view, {plugin} the name of the plugin, {key}
            // a digit.
            button.set_tooltip_text(Some(
                &gettext("{name}, of the plugin “{plugin}” ({key})").fill(&[
                    ("name", &view.name),
                    ("plugin", &view.plugin_name),
                    ("key", &key_of(index)),
                ]),
            ));
            crate::a11y::label(button, &view.name);
        }
    }
    inner.plugins.views.replace(views);
}

/// Forgets the views and what they showed (another file is opened).
pub(super) fn forget(inner: &Inner) {
    drop_loaded(inner);
    set_views(inner, Vec::new());
}

/// Asks the plugin of view `index` again, for a file that changed.
pub(super) fn reload(inner: &Rc<Inner>, index: u8) {
    drop_loaded(inner);
    show(inner, index);
}

pub(super) fn drop_loaded(inner: &Inner) {
    if let Some((_, Loaded::Text { file, .. })) = inner.plugins.loaded.take() {
        file.cancel();
    }
    inner.plugins.document.clear();
    inner.plugins.table.set_child(None::<&gtk::Widget>);
}

/// Whether the lines of the text view are shown: the file, its formatted
/// text, or the text of a plugin.
pub(super) fn shows_text(inner: &Inner) -> bool {
    inner.mode.get().is_text() || text_file(inner).is_some()
}

/// The text of the plugin shown now.
pub(super) fn text_file(inner: &Inner) -> Option<Arc<ViewerFile>> {
    let ViewerMode::Plugin(index) = inner.mode.get() else {
        return None;
    };
    match inner.plugins.loaded.borrow().as_ref() {
        Some((shown, Loaded::Text { file, .. })) if *shown == index => Some(Arc::clone(file)),
        _ => None,
    }
}

/// Whether a picture of a plugin is what is shown.
pub(super) fn shows_picture(inner: &Inner) -> bool {
    matches!(inner.mode.get(), ViewerMode::Plugin(index)
        if provider(inner, index).is_some_and(|view| view.is_picture()))
}

/// The highlighting of the lines of a plugin's text, to be put on them.
pub(super) fn spans(inner: &Inner) -> Option<Arc<SpanMap>> {
    let ViewerMode::Plugin(index) = inner.mode.get() else {
        return None;
    };
    match inner.plugins.loaded.borrow().as_ref() {
        Some((shown, Loaded::Text { spans, .. }))
            if *shown == index && inner.syntax_enabled.get() =>
        {
            Some(Arc::clone(spans))
        }
        _ => None,
    }
}

/// Gives the lines their colours.
pub(super) fn colour(lines: &mut [ViewerLine], spans: Option<&SpanMap>) {
    if let Some(spans) = spans {
        for line in lines {
            line.spans = read::spans_of_line(spans, line.number, &line.text);
        }
    }
}

/// Shows the view with this number, asking the plugin when it is not there.
pub(super) fn show(inner: &Rc<Inner>, index: u8) {
    let Some(view) = provider(inner, index) else {
        return;
    };
    let loaded =
        matches!(inner.plugins.loaded.borrow().as_ref(), Some((shown, _)) if *shown == index);
    if loaded {
        display(inner, index);
        return;
    }
    show_page(inner, WAIT_PAGE);
    request(inner, index, view);
}

fn request(inner: &Rc<Inner>, index: u8, view: Provider) {
    drop_loaded(inner);
    if view.is_picture() {
        inner.image.set_paintable(None::<&gtk::gdk::Paintable>);
        inner.image_size.set(None);
        inner.drawing.replace(None);
    }
    let (cancel, generation) = replace_operation_cancel(inner);
    let subject = Subject {
        name: inner
            .name
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        input: Input::File {
            path: inner.path.clone(),
            // A temporary copy has another name: the plugin reads it
            // through lcmd.
            tell_path: inner.member.is_none(),
        },
    };
    // Translators: viewer status while a plugin reads the file; {name} is what
    // the plugin calls its view.
    inner
        .status
        .set_text(&gettext("Loading {name}…").fill(&[("name", &view.name)]));
    let sender = inner.sender.clone();
    if let Err(error) = thread::Builder::new()
        .name("viewer-plugin".into())
        .spawn(move || {
            let result = answer(&view, &subject, &cancel);
            if !cancel.is_cancelled() && !matches!(result, Err(Failure::Cancelled)) {
                let result = result.map_err(|failure| match failure {
                    Failure::Message(message) => message,
                    Failure::Cancelled => String::new(),
                });
                let _ = sender.send((generation, Event::Plugin(index, result)));
            }
        })
    {
        inner.busy.set(false);
        inner
            .status
            // Translators: {error} is the reason the operation could not start.
            .set_text(&gettext("Cannot start preview: {error}").fill(&[("error", &error)]));
    }
}

fn answer(view: &Provider, subject: &Subject, cancel: &CancelToken) -> Result<Answer, Failure> {
    let viewers = crate::plugins::viewers::viewers();
    if !view.is_picture() {
        return read::show(viewers, view, subject, cancel)
            .map(|shown| Answer::Shown(Box::new(shown)));
    }
    let picture = read::picture(viewers, view, subject, None, None, cancel)?;
    let _one = DECODING.lock().unwrap_or_else(PoisonError::into_inner);
    if cancel.is_cancelled() {
        return Err(Failure::Cancelled);
    }
    pictures::from_plugin(picture, None)
        .map(|picture| Answer::Picture(pictures::shown(picture)))
        .map_err(|error| Failure::Message(failed_to_decode(view, &error.to_string())))
}

fn failed_to_decode(view: &Provider, error: &str) -> String {
    // Translators: {plugin} is the name of a plugin, {error} the reason.
    gettext("The picture of the plugin “{plugin}” cannot be shown: {error}")
        .fill(&[("plugin", &view.plugin_name), ("error", &error)])
}

/// What the plugin sent: keep it and show it.
pub(super) fn handle(inner: &Rc<Inner>, index: u8, result: Result<Answer, String>) {
    if inner.mode.get() != ViewerMode::Plugin(index) {
        return;
    }
    let loaded = result.and_then(|answer| match answer {
        Answer::Picture(picture) => {
            super::loading::show_picture(inner, picture);
            inner.plugins.image_from.set(Some(index));
            Ok(Loaded::Picture)
        }
        Answer::Shown(shown) => keep(inner, *shown),
    });
    match loaded {
        Ok(loaded) => {
            inner.plugins.loaded.replace(Some((index, loaded)));
            display(inner, index);
        }
        Err(error) => failed(inner, &error),
    }
    notify_ready(inner);
}

fn keep(inner: &Rc<Inner>, shown: Shown) -> Result<Loaded, String> {
    Ok(match shown {
        Shown::Text { file, spans, cut } => {
            let file = ViewerFile::open_temporary(file).map_err(|error| error.to_string())?;
            Loaded::Text {
                file: Arc::new(file),
                spans,
                cut,
            }
        }
        Shown::Markdown(document) => {
            let cut = !document.cuts.is_empty();
            inner.plugins.document.show(document, 0);
            Loaded::Document { cut }
        }
        Shown::Table { columns, rows, cut } => {
            let count = rows.len();
            let head = (!columns.is_empty()).then(|| row_text(&columns));
            let lines = rows.iter().map(|row| row_text(row)).collect();
            let copied = Rc::new((head, lines));
            let name = match inner.mode.get() {
                ViewerMode::Plugin(index) => provider(inner, index)
                    .map(|view| view.name)
                    .unwrap_or_default(),
                _ => String::new(),
            };
            inner
                .plugins
                .table
                .set_child(Some(&table(&name, columns, rows)));
            Loaded::Table {
                rows: count,
                cut,
                copied,
            }
        }
    })
}

/// Puts the page of what was loaded on screen.
fn display(inner: &Rc<Inner>, index: u8) {
    let page = match inner.plugins.loaded.borrow().as_ref() {
        Some((_, Loaded::Text { .. })) => "text",
        Some((_, Loaded::Document { .. })) => DOCUMENT_PAGE,
        Some((_, Loaded::Table { .. })) => TABLE_PAGE,
        Some((_, Loaded::Picture)) => "image",
        None => return,
    };
    show_page(inner, page);
    // The syntax of the text is the plugin's.
    if page == "text" {
        inner.syntax_list.set_visible(false);
        inner.current_offset.set(0);
        super::modes::reload_text_at(inner, 0);
    }
    status(inner, index);
    if inner.full && !root_focus_is_editable(&inner.stack) {
        focus_content(inner);
    }
}

/// The status line of a view of a plugin.
pub(super) fn status(inner: &Inner, index: u8) {
    let Some(view) = provider(inner, index) else {
        return;
    };
    let path = super::modes::shown_name(inner);
    let (lines, rows, cut) = match inner.plugins.loaded.borrow().as_ref() {
        Some((_, Loaded::Text { file, cut, .. })) => (Some(file.progress().line_count), None, *cut),
        Some((_, Loaded::Table { rows, cut, .. })) => (None, Some(*rows as u64), *cut),
        Some((_, Loaded::Document { cut })) => (None, None, *cut),
        Some((_, Loaded::Picture)) => {
            if let Some((width, height)) = inner.image_size.get() {
                // Translators: viewer status; {name} is the view of a plugin,
                // {width} and {height} the size of its picture in pixels.
                inner
                    .status
                    .set_text(&gettext("{name}: {width} × {height}").fill(&[
                        ("name", &view.name),
                        ("width", &width),
                        ("height", &height),
                    ]));
            }
            return;
        }
        None => return,
    };
    let text = if let Some(lines) = lines {
        // Translators: viewer status of a plugin's text; {path} is the file,
        // {name} the view and {n} the number of lines.
        ngettext(
            "{path} — {name}, 1 line",
            "{path} — {name}, {n} lines",
            lines,
        )
    } else if let Some(rows) = rows {
        // Translators: viewer status of a plugin's table; {path} is the file,
        // {name} the view and {n} the number of rows.
        ngettext("{path} — {name}, 1 row", "{path} — {name}, {n} rows", rows)
    } else {
        // Translators: viewer status of a plugin's view; {path} is the file and
        // {name} the view.
        gettext("{path} — {name}")
    };
    let mut text = text.fill(&[("path", &path), ("name", &view.name)]);
    if cut {
        // Translators: added to the viewer status when a plugin's view does not
        // hold everything; {status} is the rest of the status line.
        text = gettext("{status} (not complete)").fill(&[("status", &text)]);
    }
    inner.status.set_text(&text);
}

/// The plugin could not show the file: say why, and show it as lcmd would.
fn failed(inner: &Rc<Inner>, error: &str) {
    drop_loaded(inner);
    super::immersive::release(inner);
    if inner.immersive.get() {
        super::immersive::show_error(inner, error);
        inner.status.set_text(error);
        return;
    }
    // Not the picture: its size would take the place of the reason.
    let fallback = match inner.fallback_mode.get() {
        ViewerMode::Preview => ViewerMode::Hex,
        other => other,
    };
    if fallback == ViewerMode::Text {
        // Not `set_mode`: going to an offset would take the place too.
        mark_mode(inner, ViewerMode::Text);
        show_page(inner, "text");
        inner.syntax_list.set_visible(true);
        super::modes::reload_text_at(inner, 0);
    } else {
        super::modes::set_mode(inner, fallback);
    }
    inner.fallback.set(true);
    // The page that loads now must not replace the reason.
    inner.position.set(Position::Held);
    // The whole sentence, on several lines in a narrow pane.
    inner.status.set_ellipsize(gtk::pango::EllipsizeMode::None);
    inner.status.set_wrap(true);
    inner.status.set_text(error);
    crate::a11y::announce(&inner.status, error);
}

/// Scrolls a view of a plugin that is not text.
pub(super) fn scroll(inner: &Inner, kind: ScrollKey) {
    let horizontal = matches!(
        kind,
        ScrollKey::Left | ScrollKey::Right | ScrollKey::RowStart | ScrollKey::RowEnd
    );
    let window = match inner.stack.visible_child_name().as_deref() {
        Some("image") => &inner.image_scroll,
        Some(DOCUMENT_PAGE) => inner.plugins.document.widget(),
        Some(TABLE_PAGE) => &inner.plugins.table,
        _ => return,
    };
    let adjustment = if horizontal {
        window.hadjustment()
    } else {
        window.vadjustment()
    };
    scroll_adjustment(&adjustment, kind, 40.0);
}

/// Stops what the view shows from being read (the viewer closes).
pub(super) fn cancel(inner: &Inner) {
    inner.plugins.document.cancel();
    if let Some((_, Loaded::Text { file, .. })) = inner.plugins.loaded.borrow().as_ref() {
        file.cancel();
    }
}

/// A row of a table as it is copied: the cells separated by tabs.
fn row_text(row: &[String]) -> String {
    row.join("\t").replace('\0', "\u{2400}")
}

/// The byte of its row's text that the cell of `column` starts at.
fn cell_base(row: &[String], column: usize) -> usize {
    row.iter()
        .take(column)
        .map(|cell| cell.replace('\0', "\u{2400}").len() + 1)
        .sum()
}

/// The headings and rows of the table shown, if one is loaded.
pub(super) fn table_rows(inner: &Inner) -> Option<(Option<String>, Vec<String>)> {
    match inner.plugins.loaded.borrow().as_ref() {
        Some((_, Loaded::Table { copied, .. })) => Some((copied.0.clone(), copied.1.clone())),
        _ => None,
    }
}

/// A table of the rows of a plugin; without `columns` they are pairs of a key
/// and a value.
fn table(name: &str, columns: Vec<String>, rows: Vec<Vec<String>>) -> gtk::ColumnView {
    let titles = if columns.is_empty() {
        vec![
            // Translators: heading of a column of a table of keys and values.
            gettext("Name"),
            // Translators: heading of a column of a table of keys and values.
            gettext("Value"),
        ]
    } else {
        columns
    };
    let count = rows.len();
    let rows = Rc::new(rows);
    let model = gtk::SingleSelection::new(Some(gtk::StringList::new(
        &std::iter::repeat_n("", count).collect::<Vec<_>>(),
    )));
    let view = gtk::ColumnView::new(Some(model.clone()));
    view.set_widget_name("viewer-plugin-table");
    view.set_show_column_separators(true);
    crate::a11y::name_list(&view, name);
    let columns = titles.len();
    for (column, title) in titles.into_iter().enumerate() {
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            if let Some(cell) = item.downcast_ref::<gtk::ColumnViewCell>() {
                let label = gtk::Label::new(None);
                label.set_xalign(0.0);
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                label.set_width_chars(8);
                label.set_max_width_chars(60);
                cell.set_child(Some(&label));
            }
        });
        let rows = Rc::clone(&rows);
        factory.connect_bind(move |_, item| {
            let Some(cell) = item.downcast_ref::<gtk::ColumnViewCell>() else {
                return;
            };
            let Some(label) = cell.child().and_downcast::<gtk::Label>() else {
                return;
            };
            let text = rows
                .get(cell.position() as usize)
                .and_then(|row| row.get(column))
                .map_or("", String::as_str);
            label.set_text(text);
            let base = rows
                .get(cell.position() as usize)
                .map_or(0, |row| cell_base(row, column));
            label.set_widget_name(&super::selection::place(u64::from(cell.position()), base));
            label.set_tooltip_text((text.chars().count() > 60).then_some(text));
        });
        let header = gtk::ColumnViewColumn::new(Some(&title), Some(factory));
        header.set_resizable(true);
        header.set_expand(column + 1 == columns);
        view.append_column(&header);
    }
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed(move |controller, key, _, modifiers| {
        let copy = modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK)
            && matches!(key, gtk::gdk::Key::c | gtk::gdk::Key::C);
        let Some(widget) = controller.widget().filter(|_| copy) else {
            return glib::Propagation::Proceed;
        };
        if let Some(row) = rows.get(model.selected() as usize) {
            widget.clipboard().set_text(&row_text(row));
        }
        glib::Propagation::Stop
    });
    view.add_controller(keys);
    view
}

/// The page shown while the plugin works.
pub(super) fn wait_page() -> gtk::Widget {
    let spinner = libadwaita::Spinner::new();
    spinner.set_halign(gtk::Align::Center);
    spinner.set_valign(gtk::Align::Center);
    spinner.set_size_request(32, 32);
    // It takes the focus, so that the viewer's keys work meanwhile.
    let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    page.set_focusable(true);
    spinner.set_vexpand(true);
    spinner.set_hexpand(true);
    page.append(&spinner);
    crate::a11y::label(&page, &gettext("Loading…"));
    page.upcast()
}

/// Called when the lines of a plugin's text were loaded: its own status line.
pub(super) fn lines_status(inner: &Rc<Inner>) -> bool {
    match inner.mode.get() {
        ViewerMode::Plugin(index) => {
            status(inner, index);
            true
        }
        _ => false,
    }
}
