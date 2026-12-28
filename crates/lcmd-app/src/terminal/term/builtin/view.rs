//! The GTK widget that draws the emulator's screen and turns input into bytes.
//!
//! A custom widget whose `snapshot` paints the visible grid with Pango: one
//! layout per run of cells with the same attributes, placed on the cell grid.
//! It redraws only when the emulator reports output (`refresh`), on input
//! that changes what is shown, focus changes and the cursor blink timer; there
//! is no tick callback.

#![allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use alacritty_terminal::event::WindowSize;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::CursorShape;
use gtk::gdk::{self, Key, ModifierType};
use gtk::glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{graphene, pango};

use super::colors::{Palette, pack};
use super::emulator::SharedTerm;
use super::keys::{self, MouseAction, MouseButton};
use crate::i18n::gettext;
use crate::term::palette::{rgba, theme};

/// Lines scrolled per wheel notch.
const WHEEL_LINES: f64 = 3.0;

type InputHandler = Rc<dyn Fn(Vec<u8>)>;
type ResizeHandler = Rc<dyn Fn(WindowSize)>;
type SubmitHandler = Rc<dyn Fn()>;

/// The size of one character cell in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    width: f64,
    height: f64,
    ascent: f64,
}

mod imp {
    #[allow(clippy::wildcard_imports)]
    use super::*;

    pub struct TermView {
        pub term: RefCell<Option<SharedTerm>>,
        pub palette: Cell<Palette>,
        pub font: RefCell<pango::FontDescription>,
        pub metrics: Cell<Metrics>,
        /// Columns and lines of the screen as last sent to the emulator.
        pub grid: Cell<(usize, usize)>,
        pub focused: Cell<bool>,
        pub cursor_on: Cell<bool>,
        pub selecting: Cell<bool>,
        pub scroll_remainder: Cell<f64>,
        /// The last pointer position, for wheel reports.
        pub pointer: Cell<(f64, f64)>,
        pub updating_adjustment: Cell<bool>,
        pub input: RefCell<Option<InputHandler>>,
        pub resized: RefCell<Option<ResizeHandler>>,
        pub submitted: RefCell<Option<SubmitHandler>>,
        pub adjustment: OnceCell<gtk::Adjustment>,
        pub im: OnceCell<gtk::IMMulticontext>,
        pub blink: RefCell<Option<glib::SourceId>>,
    }

    impl Default for TermView {
        fn default() -> Self {
            Self {
                term: RefCell::new(None),
                palette: Cell::new(Palette::new(theme(false))),
                font: RefCell::new(super::default_font()),
                metrics: Cell::new(Metrics {
                    width: 8.0,
                    height: 16.0,
                    ascent: 12.0,
                }),
                grid: Cell::new((80, 24)),
                focused: Cell::new(false),
                cursor_on: Cell::new(true),
                selecting: Cell::new(false),
                scroll_remainder: Cell::new(0.0),
                pointer: Cell::new((0.0, 0.0)),
                updating_adjustment: Cell::new(false),
                input: RefCell::new(None),
                resized: RefCell::new(None),
                submitted: RefCell::new(None),
                adjustment: OnceCell::new(),
                im: OnceCell::new(),
                blink: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TermView {
        const NAME: &'static str = "LcmdTermView";
        type Type = super::TermView;
        type ParentType = gtk::Widget;

        fn class_init(class: &mut Self::Class) {
            class.set_css_name("lcmd-terminal");
            class.set_accessible_role(gtk::AccessibleRole::Terminal);
        }
    }

    impl ObjectImpl for TermView {
        fn constructed(&self) {
            self.parent_constructed();
            let view = self.obj();
            view.set_focusable(true);
            view.set_can_focus(true);
            view.set_hexpand(true);
            view.set_vexpand(true);
            view.set_overflow(gtk::Overflow::Hidden);
            view.set_cursor_from_name(Some("text"));
            view.update_property(&[gtk::accessible::Property::Label(&gettext("Terminal"))]);
            let adjustment = gtk::Adjustment::new(0.0, 0.0, 24.0, 1.0, 24.0, 24.0);
            let weak = view.downgrade();
            adjustment.connect_value_changed(move |adjustment| {
                if let Some(view) = weak.upgrade() {
                    view.adjustment_changed(adjustment.value());
                }
            });
            let _ = self.adjustment.set(adjustment);
            let im = gtk::IMMulticontext::new();
            let weak = view.downgrade();
            im.connect_commit(move |_, text| {
                if let Some(view) = weak.upgrade() {
                    view.send_text(text);
                }
            });
            let _ = self.im.set(im);
            view.install_controllers();
            view.update_metrics();
        }

        fn dispose(&self) {
            if let Some(source) = self.blink.take() {
                source.remove();
            }
            if let Some(im) = self.im.get() {
                im.set_client_widget(None::<&gtk::Widget>);
            }
        }
    }

    impl WidgetImpl for TermView {
        fn realize(&self) {
            self.parent_realize();
            if let Some(im) = self.im.get() {
                im.set_client_widget(Some(&*self.obj()));
            }
        }

        fn unrealize(&self) {
            if let Some(im) = self.im.get() {
                // GTK unrealizes a removed widget before it moves the focus
                // off it, so the focus-out would reach the context after it
                // lost its surface; on Windows that leaves the input method's
                // message filter registered on freed memory (see
                // `ime_focus.rs`). End the focus while the surface is known.
                if self.focused.get() {
                    im.focus_out();
                }
                im.set_client_widget(None::<&gtk::Widget>);
            }
            self.parent_unrealize();
        }

        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let metrics = self.metrics.get();
            let (minimum, natural) = match orientation {
                gtk::Orientation::Horizontal => (2.0 * metrics.width, 80.0 * metrics.width),
                _ => (metrics.height, 24.0 * metrics.height),
            };
            let border = 2 * PADDING;
            (
                ceil_pixels(minimum) + border,
                ceil_pixels(natural) + border,
                -1,
                -1,
            )
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            self.obj().resize_to(width, height);
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.obj().paint(snapshot);
        }
    }
}

glib::wrapper! {
    pub struct TermView(ObjectSubclass<imp::TermView>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

/// Inner padding (pixels) around the text grid, painted in the terminal's
/// background colour; the grid, the pty size and the pointer mapping exclude it.
const PADDING: i32 = 8;

/// Number of whole cells that fit into `extent` pixels after the padding.
fn cells_in(extent: i32, cell: f64) -> usize {
    let inner = f64::from((extent - 2 * PADDING).max(0));
    clamp_cell(inner / cell, usize::MAX)
}

/// The cell index for a pointer coordinate (padding removed, clamped).
fn cell_for(coordinate: f64, cell: f64, count: usize) -> usize {
    clamp_cell((coordinate - f64::from(PADDING)) / cell, count)
}

#[allow(clippy::cast_possible_truncation)]
fn ceil_pixels(value: f64) -> i32 {
    value.ceil() as i32
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn clamp_cell(value: f64, count: usize) -> usize {
    (value.floor().max(0.0) as usize).min(count.saturating_sub(1))
}

fn default_font() -> pango::FontDescription {
    pango::FontDescription::from_string(if cfg!(windows) {
        "Cascadia Mono, Consolas, monospace 10"
    } else {
        "monospace 10"
    })
}

impl Default for TermView {
    fn default() -> Self {
        Self::new()
    }
}

/// A run of cells drawn with one layout.
struct Run {
    column: usize,
    cells: usize,
    text: String,
    key: RunKey,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
struct RunKey {
    foreground: u32,
    bold: bool,
    italic: bool,
    underline: bool,
    strikeout: bool,
}

/// A background rectangle of cells.
struct Fill {
    column: usize,
    cells: usize,
    color: u32,
}

impl TermView {
    #[must_use]
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// The vertical scrolling position, in lines of history; the scrollbar
    /// of the widget's container uses it.
    #[must_use]
    pub fn adjustment(&self) -> gtk::Adjustment {
        self.imp().adjustment.get().cloned().unwrap_or_default()
    }

    /// The emulator's term, once the shell is started.
    #[must_use]
    pub fn term(&self) -> Option<SharedTerm> {
        self.imp().term.borrow().clone()
    }

    /// The font in use.
    #[must_use]
    pub fn font(&self) -> pango::FontDescription {
        self.imp().font.borrow().clone()
    }

    pub fn set_term(&self, term: SharedTerm) {
        *self.imp().term.borrow_mut() = Some(term);
        self.queue_draw();
    }

    /// Bytes the user types, pastes or the mouse reports.
    pub fn connect_input(&self, handler: impl Fn(Vec<u8>) + 'static) {
        *self.imp().input.borrow_mut() = Some(Rc::new(handler));
    }

    /// The screen size in cells changed.
    pub fn connect_resized(&self, handler: impl Fn(WindowSize) + 'static) {
        *self.imp().resized.borrow_mut() = Some(Rc::new(handler));
    }

    /// The user pressed Enter.
    pub fn connect_submitted(&self, handler: impl Fn() + 'static) {
        *self.imp().submitted.borrow_mut() = Some(Rc::new(handler));
    }

    pub fn set_dark(&self, dark: bool) {
        self.imp().palette.set(Palette::new(theme(dark)));
        self.queue_draw();
    }

    pub fn set_font(&self, font: Option<&pango::FontDescription>) {
        let mut description = default_font();
        if let Some(font) = font {
            description.merge(Some(font), true);
        }
        *self.imp().font.borrow_mut() = description;
        self.update_metrics();
        self.queue_resize();
        self.queue_draw();
    }

    /// The emulator has new output: redraw and update the scrollbar.
    pub fn refresh(&self) {
        self.update_adjustment();
        self.queue_draw();
    }

    /// The colours in use.
    #[must_use]
    pub fn palette(&self) -> Palette {
        self.imp().palette.get()
    }

    /// Columns of the screen.
    #[must_use]
    pub fn columns(&self) -> usize {
        self.imp().grid.get().0
    }

    /// Column of the cursor.
    #[must_use]
    pub fn cursor_column(&self) -> usize {
        self.with_term(|term| term.grid().cursor.point.column.0)
            .unwrap_or(0)
    }

    fn with_term<R>(
        &self,
        f: impl FnOnce(&mut alacritty_terminal::Term<super::emulator::Listener>) -> R,
    ) -> Option<R> {
        let term = self.imp().term.borrow().clone()?;
        let mut term = term.lock();
        Some(f(&mut term))
    }

    fn mode(&self) -> TermMode {
        self.with_term(|term| *term.mode()).unwrap_or_default()
    }

    fn send(&self, bytes: Vec<u8>) {
        let handler = self.imp().input.borrow().clone();
        if let Some(handler) = handler {
            handler(bytes);
        }
    }

    /// Typed or committed text: back to the bottom of the scrollback and on
    /// to the shell.
    fn send_text(&self, text: &str) {
        self.scroll_to_bottom();
        self.send(text.as_bytes().to_vec());
    }

    fn scroll_to_bottom(&self) {
        let scrolled = self
            .with_term(|term| {
                let scrolled = term.grid().display_offset() > 0;
                if scrolled {
                    term.scroll_display(Scroll::Bottom);
                }
                scrolled
            })
            .unwrap_or(false);
        if scrolled {
            self.refresh();
        }
    }

    // --- Metrics and size -------------------------------------------------

    fn update_metrics(&self) {
        let font = self.imp().font.borrow().clone();
        let layout = self.create_pango_layout(Some("0000000000"));
        layout.set_font_description(Some(&font));
        let (width, _) = layout.size();
        let metrics = self.pango_context().metrics(Some(&font), None);
        let scale = f64::from(pango::SCALE);
        let ascent = f64::from(metrics.ascent()) / scale;
        let descent = f64::from(metrics.descent()) / scale;
        let measured = Metrics {
            width: (f64::from(width) / scale / 10.0).max(1.0),
            height: (ascent + descent).ceil().max(1.0),
            ascent,
        };
        self.imp().metrics.set(measured);
    }

    fn resize_to(&self, width: i32, height: i32) {
        let metrics = self.imp().metrics.get();
        let columns = cells_in(width, metrics.width).max(2);
        let lines = cells_in(height, metrics.height).max(1);
        if (columns, lines) == self.imp().grid.get() {
            return;
        }
        self.imp().grid.set((columns, lines));
        let size = self.window_size();
        let handler = self.imp().resized.borrow().clone();
        if let Some(handler) = handler {
            handler(size);
        }
        self.update_adjustment();
    }

    /// The screen size for the emulator and the pty.
    #[must_use]
    pub fn window_size(&self) -> WindowSize {
        let (columns, lines) = self.imp().grid.get();
        let metrics = self.imp().metrics.get();
        let cell = |value: f64| u16::try_from(ceil_pixels(value)).unwrap_or(u16::MAX);
        WindowSize {
            num_lines: u16::try_from(lines).unwrap_or(u16::MAX),
            num_cols: u16::try_from(columns).unwrap_or(u16::MAX),
            cell_width: cell(metrics.width),
            cell_height: cell(metrics.height),
        }
    }

    fn update_adjustment(&self) {
        let Some(adjustment) = self.imp().adjustment.get() else {
            return;
        };
        let Some((history, offset, lines)) = self.with_term(|term| {
            (
                term.history_size(),
                term.grid().display_offset(),
                term.screen_lines(),
            )
        }) else {
            return;
        };
        // Lines are the unit: the top of the view is `history - offset`.
        let to_f64 = |value: usize| f64::from(u32::try_from(value).unwrap_or(u32::MAX));
        self.imp().updating_adjustment.set(true);
        adjustment.configure(
            to_f64(history.saturating_sub(offset)),
            0.0,
            to_f64(history + lines),
            1.0,
            to_f64(lines),
            to_f64(lines),
        );
        self.imp().updating_adjustment.set(false);
    }

    /// The user moved the scrollbar.
    fn adjustment_changed(&self, value: f64) {
        if self.imp().updating_adjustment.get() {
            return;
        }
        #[allow(clippy::cast_possible_truncation)]
        let top = value.round() as i64;
        self.with_term(|term| {
            let history = i64::try_from(term.history_size()).unwrap_or(0);
            let offset = i64::try_from(term.grid().display_offset()).unwrap_or(0);
            let wanted = (history - top).clamp(0, history);
            let delta = i32::try_from(wanted - offset).unwrap_or(0);
            if delta != 0 {
                term.scroll_display(Scroll::Delta(delta));
            }
        });
        self.queue_draw();
    }

    // --- Painting ---------------------------------------------------------

    #[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
    fn paint(&self, snapshot: &gtk::Snapshot) {
        let imp = self.imp();
        let palette = imp.palette.get();
        let metrics = imp.metrics.get();
        let font = imp.font.borrow().clone();
        let focused = imp.focused.get();
        let cursor_on = imp.cursor_on.get();
        let (width, height) = (self.width() as f32, self.height() as f32);
        snapshot.append_color(
            &rgba(pack(palette.background())),
            &graphene::Rect::new(0.0, 0.0, width, height),
        );
        snapshot.translate(&graphene::Point::new(PADDING as f32, PADDING as f32));
        let Some(term) = imp.term.borrow().clone() else {
            return;
        };
        let term = term.lock();
        let content = term.renderable_content();
        let offset = i32::try_from(content.display_offset).unwrap_or(0);
        let cursor = content.cursor;
        let overrides = content.colors;
        let selection = content.selection;
        let background = pack(palette.background());
        let block = focused && cursor_on && cursor.shape == CursorShape::Block;
        let cursor_color = pack(palette.resolve(
            alacritty_terminal::vte::ansi::Color::Named(
                alacritty_terminal::vte::ansi::NamedColor::Cursor,
            ),
            overrides,
        ));

        let mut line = None;
        let mut fills: Vec<Fill> = Vec::new();
        let mut runs: Vec<Run> = Vec::new();
        let flush = |line: Option<i32>, fills: &mut Vec<Fill>, runs: &mut Vec<Run>| {
            let Some(line) = line else {
                return;
            };
            let top = f64::from(line) * metrics.height;
            for fill in fills.drain(..) {
                snapshot.append_color(
                    &rgba(fill.color),
                    &graphene::Rect::new(
                        (fill.column as f64 * metrics.width) as f32,
                        top as f32,
                        (fill.cells as f64 * metrics.width).ceil() as f32,
                        metrics.height as f32,
                    ),
                );
            }
            for run in runs.drain(..) {
                let text = run.text.trim_end_matches(' ');
                if text.is_empty() && !run.key.underline && !run.key.strikeout {
                    continue;
                }
                let layout = self.create_pango_layout(Some(text));
                layout.set_font_description(Some(&font));
                let attributes = pango::AttrList::new();
                if run.key.bold {
                    attributes.insert(pango::AttrInt::new_weight(pango::Weight::Bold));
                }
                if run.key.italic {
                    attributes.insert(pango::AttrInt::new_style(pango::Style::Italic));
                }
                if run.key.underline {
                    attributes.insert(pango::AttrInt::new_underline(pango::Underline::Single));
                }
                if run.key.strikeout {
                    attributes.insert(pango::AttrInt::new_strikethrough(true));
                }
                layout.set_attributes(Some(&attributes));
                snapshot.save();
                snapshot.translate(&graphene::Point::new(
                    (run.column as f64 * metrics.width) as f32,
                    top as f32,
                ));
                snapshot.append_layout(&layout, &rgba(run.key.foreground));
                snapshot.restore();
            }
        };

        for indexed in content.display_iter {
            let cell = indexed.cell;
            let point = indexed.point;
            let viewport = point.line.0 + offset;
            if line != Some(viewport) {
                flush(line, &mut fills, &mut runs);
                line = Some(viewport);
            }
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let column = point.column.0;
            let cells = if cell.flags.contains(Flags::WIDE_CHAR) {
                2
            } else {
                1
            };
            let mut colors = palette.cell_colors(cell.fg, cell.bg, cell.flags, overrides);
            let selected = selection
                .is_some_and(|range| range.contains_cell(&indexed, cursor.point, cursor.shape));
            if selected {
                colors.swap();
            }
            let mut fill = colors.fill;
            let mut foreground = colors.visible_foreground();
            if block && point == cursor.point {
                foreground = background;
                fill = cursor_color;
            }
            if fill != background {
                match fills.last_mut() {
                    Some(last) if last.color == fill && last.column + last.cells == column => {
                        last.cells += cells;
                    }
                    _ => fills.push(Fill {
                        column,
                        cells,
                        color: fill,
                    }),
                }
            }
            if cell.flags.contains(Flags::HIDDEN) {
                continue;
            }
            let key = RunKey {
                foreground,
                bold: cell.flags.contains(Flags::BOLD),
                italic: cell.flags.contains(Flags::ITALIC),
                underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
                strikeout: cell.flags.contains(Flags::STRIKEOUT),
            };
            let blank = cell.c == ' ' || cell.c == '\0';
            let decorated = key.underline || key.strikeout;
            let wide = cells == 2;
            match runs.last_mut() {
                Some(last)
                    if last.key == key
                        && last.column + last.cells == column
                        && !wide
                        && last.cells == last.text.chars().count() =>
                {
                    last.text.push(if blank { ' ' } else { cell.c });
                    push_zero_width(&mut last.text, cell);
                    last.cells += 1;
                }
                _ if blank && !decorated => {}
                _ => {
                    let mut text = String::new();
                    text.push(if blank { ' ' } else { cell.c });
                    push_zero_width(&mut text, cell);
                    runs.push(Run {
                        column,
                        cells,
                        text,
                        key,
                    });
                }
            }
        }
        flush(line, &mut fills, &mut runs);

        // The cursor, unless it was drawn as an inverted cell.
        let viewport = cursor.point.line.0 + offset;
        let rows = i32::try_from(term.screen_lines()).unwrap_or(0);
        if cursor.shape != CursorShape::Hidden && (0..rows).contains(&viewport) {
            let x = cursor.point.column.0 as f64 * metrics.width;
            let y = f64::from(viewport) * metrics.height;
            let color = rgba(cursor_color);
            let cell = |x: f64, y: f64, w: f64, h: f64| {
                graphene::Rect::new(x as f32, y as f32, w as f32, h as f32)
            };
            if !focused {
                // Hollow block.
                let (w, h) = (metrics.width, metrics.height);
                for rect in [
                    cell(x, y, w, 1.0),
                    cell(x, y + h - 1.0, w, 1.0),
                    cell(x, y, 1.0, h),
                    cell(x + w - 1.0, y, 1.0, h),
                ] {
                    snapshot.append_color(&color, &rect);
                }
            } else if cursor_on {
                match cursor.shape {
                    CursorShape::Underline => snapshot.append_color(
                        &color,
                        &cell(x, y + metrics.height - 2.0, metrics.width, 2.0),
                    ),
                    CursorShape::Beam => {
                        snapshot.append_color(&color, &cell(x, y, 2.0, metrics.height));
                    }
                    _ => {}
                }
            }
        }
    }

    /// Show the cursor as an outline or solid and restart the blink.
    fn set_focused(&self, focused: bool) {
        self.imp().focused.set(focused);
        self.imp().cursor_on.set(true);
        self.restart_blink();
        if self.mode().contains(TermMode::FOCUS_IN_OUT) {
            self.send(if focused {
                b"\x1b[I".to_vec()
            } else {
                b"\x1b[O".to_vec()
            });
        }
        self.queue_draw();
    }

    /// Blink like other GTK text, while focused, for the system's blink time
    /// (a timer, not a tick callback: nothing wakes while it is off).
    fn restart_blink(&self) {
        if let Some(source) = self.imp().blink.take() {
            source.remove();
        }
        let Some(settings) = gtk::Settings::default() else {
            return;
        };
        if !self.imp().focused.get() || !settings.is_gtk_cursor_blink() {
            return;
        }
        let half = u64::try_from(settings.gtk_cursor_blink_time().max(200) / 2).unwrap_or(500);
        let timeout = u64::try_from(settings.gtk_cursor_blink_timeout().max(1)).unwrap_or(10);
        let started = std::time::Instant::now();
        let weak = self.downgrade();
        let id = glib::timeout_add_local(std::time::Duration::from_millis(half), move || {
            let Some(view) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let on = if started.elapsed().as_secs() >= timeout {
                true
            } else {
                !view.imp().cursor_on.get()
            };
            view.imp().cursor_on.set(on);
            view.queue_draw();
            if started.elapsed().as_secs() >= timeout {
                // Steady again; `blink` is cleared by this source ending.
                let _ = view.imp().blink.take();
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
        *self.imp().blink.borrow_mut() = Some(id);
    }

    // --- Input ------------------------------------------------------------

    fn install_controllers(&self) {
        let im = self.imp().im.get().cloned();
        let keys_controller = gtk::EventControllerKey::new();
        if let Some(im) = &im {
            keys_controller.set_im_context(Some(im));
        }
        let weak = self.downgrade();
        keys_controller.connect_key_pressed(move |_, key, _, state| match weak.upgrade() {
            Some(view) if view.key_pressed(key, state) => glib::Propagation::Stop,
            _ => glib::Propagation::Proceed,
        });
        self.add_controller(keys_controller);

        let focus = gtk::EventControllerFocus::new();
        let weak = self.downgrade();
        let im_enter = im.clone();
        focus.connect_enter(move |_| {
            if let Some(view) = weak.upgrade() {
                if let Some(im) = &im_enter {
                    im.focus_in();
                }
                view.set_focused(true);
            }
        });
        let weak = self.downgrade();
        focus.connect_leave(move |_| {
            if let Some(view) = weak.upgrade() {
                if let Some(im) = &im {
                    im.focus_out();
                }
                view.set_focused(false);
            }
        });
        self.add_controller(focus);

        let click = gtk::GestureClick::new();
        click.set_button(0);
        let weak = self.downgrade();
        click.connect_pressed(move |gesture, presses, x, y| {
            if let Some(view) = weak.upgrade() {
                view.pointer_pressed(gesture, presses, x, y);
            }
        });
        let weak = self.downgrade();
        click.connect_released(move |gesture, _, x, y| {
            if let Some(view) = weak.upgrade() {
                view.pointer_released(gesture, x, y);
            }
        });
        self.add_controller(click);

        let motion = gtk::EventControllerMotion::new();
        let weak = self.downgrade();
        motion.connect_motion(move |controller, x, y| {
            if let Some(view) = weak.upgrade() {
                view.pointer_moved(controller.current_event_state(), x, y);
            }
        });
        self.add_controller(motion);

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let weak = self.downgrade();
        scroll.connect_scroll(move |controller, _, dy| match weak.upgrade() {
            Some(view) => {
                view.wheel(controller.current_event_state(), dy);
                glib::Propagation::Stop
            }
            None => glib::Propagation::Proceed,
        });
        self.add_controller(scroll);
    }

    /// A key the input method did not take. True when it was used.
    fn key_pressed(&self, key: Key, state: ModifierType) -> bool {
        if state & !ModifierType::LOCK_MASK == ModifierType::SHIFT_MASK
            && let Some(scroll) = match key {
                Key::Page_Up => Some(Scroll::PageUp),
                Key::Page_Down => Some(Scroll::PageDown),
                Key::Home => Some(Scroll::Top),
                Key::End => Some(Scroll::Bottom),
                _ => None,
            }
        {
            // Shift+PageUp and friends move through the scrollback.
            self.with_term(|term| term.scroll_display(scroll));
            self.refresh();
            return true;
        }
        let Some(bytes) = keys::encode_key(key, state, self.mode()) else {
            return false;
        };
        if matches!(key, Key::Return | Key::KP_Enter | Key::ISO_Enter)
            && !state.intersects(ModifierType::CONTROL_MASK | ModifierType::ALT_MASK)
        {
            let handler = self.imp().submitted.borrow().clone();
            if let Some(handler) = handler {
                handler();
            }
        }
        self.scroll_to_bottom();
        self.send(bytes);
        true
    }

    /// The cell under a pointer position and which half of it.
    fn cell_at(&self, x: f64, y: f64) -> (Point, Side, usize, usize) {
        let metrics = self.imp().metrics.get();
        let (columns, lines) = self.imp().grid.get();
        let column = cell_for(x, metrics.width, columns);
        let row = cell_for(y, metrics.height, lines);
        let side = if x - f64::from(PADDING) - column as f64 * metrics.width < metrics.width / 2.0 {
            Side::Left
        } else {
            Side::Right
        };
        let offset = self
            .with_term(|term| i32::try_from(term.grid().display_offset()).unwrap_or(0))
            .unwrap_or(0);
        let line = i32::try_from(row).unwrap_or(0) - offset;
        (Point::new(Line(line), Column(column)), side, column, row)
    }

    fn reporting(&self, state: ModifierType) -> bool {
        self.mode().intersects(TermMode::MOUSE_MODE) && !state.contains(ModifierType::SHIFT_MASK)
    }

    fn report_mouse(
        &self,
        button: MouseButton,
        action: MouseAction,
        state: ModifierType,
        column: usize,
        row: usize,
    ) {
        if let Some(bytes) = keys::encode_mouse(button, action, column, row, state, self.mode()) {
            self.send(bytes);
        }
    }

    fn pointer_pressed(&self, gesture: &gtk::GestureClick, presses: i32, x: f64, y: f64) {
        self.grab_focus();
        let state = gesture.current_event_state();
        let (point, side, column, row) = self.cell_at(x, y);
        let button = gesture.current_button();
        if self.reporting(state) {
            let reported = match button {
                1 => MouseButton::Left,
                2 => MouseButton::Middle,
                _ => MouseButton::Right,
            };
            self.report_mouse(reported, MouseAction::Press, state, column, row);
            return;
        }
        match button {
            1 => {
                let kind = match presses {
                    1 => SelectionType::Simple,
                    2 => SelectionType::Semantic,
                    _ => SelectionType::Lines,
                };
                self.with_term(|term| {
                    term.selection = Some(Selection::new(kind, point, side));
                });
                self.imp().selecting.set(true);
                self.queue_draw();
            }
            2 => self.paste_primary(),
            3 => {
                // As in the Windows console: with a selection, copy it; else paste.
                if self.has_selection() {
                    self.copy();
                    self.clear_selection();
                } else {
                    self.paste();
                }
            }
            _ => {}
        }
    }

    fn pointer_released(&self, gesture: &gtk::GestureClick, x: f64, y: f64) {
        let state = gesture.current_event_state();
        let (_, _, column, row) = self.cell_at(x, y);
        if self.imp().selecting.replace(false) {
            if self.has_selection() {
                self.copy_to_primary();
            } else {
                self.clear_selection();
            }
        } else if self.reporting(state) {
            let reported = match gesture.current_button() {
                1 => MouseButton::Left,
                2 => MouseButton::Middle,
                _ => MouseButton::Right,
            };
            self.report_mouse(reported, MouseAction::Release, state, column, row);
        }
    }

    fn pointer_moved(&self, state: ModifierType, x: f64, y: f64) {
        self.imp().pointer.set((x, y));
        let (point, side, column, row) = self.cell_at(x, y);
        if self.imp().selecting.get() {
            self.with_term(|term| {
                if let Some(selection) = term.selection.as_mut() {
                    selection.update(point, side);
                }
            });
            self.queue_draw();
        } else if self.reporting(state) {
            let held = if state.contains(ModifierType::BUTTON1_MASK) {
                MouseButton::Left
            } else if state.contains(ModifierType::BUTTON2_MASK) {
                MouseButton::Middle
            } else if state.contains(ModifierType::BUTTON3_MASK) {
                MouseButton::Right
            } else {
                MouseButton::None
            };
            self.report_mouse(held, MouseAction::Motion, state, column, row);
        }
    }

    fn wheel(&self, state: ModifierType, dy: f64) {
        let total = self.imp().scroll_remainder.get() + dy * WHEEL_LINES;
        #[allow(clippy::cast_possible_truncation)]
        let lines = total.trunc() as i32;
        self.imp().scroll_remainder.set(total - f64::from(lines));
        if lines == 0 {
            return;
        }
        let mode = self.mode();
        let up = lines < 0;
        let count = lines.unsigned_abs();
        if self.reporting(state) {
            let (x, y) = self.imp().pointer.get();
            let (_, _, column, row) = self.cell_at(x, y);
            let button = if up {
                MouseButton::WheelUp
            } else {
                MouseButton::WheelDown
            };
            for _ in 0..count {
                self.report_mouse(button, MouseAction::Press, state, column, row);
            }
        } else if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
            let arrow = match (up, mode.contains(TermMode::APP_CURSOR)) {
                (true, true) => &b"\x1bOA"[..],
                (true, false) => b"\x1b[A",
                (false, true) => b"\x1bOB",
                (false, false) => b"\x1b[B",
            };
            let mut bytes = Vec::new();
            for _ in 0..count {
                bytes.extend_from_slice(arrow);
            }
            self.send(bytes);
        } else {
            let delta = i32::try_from(count).unwrap_or(i32::MAX);
            let delta = if up { delta } else { -delta };
            self.with_term(|term| term.scroll_display(Scroll::Delta(delta)));
            self.refresh();
        }
    }

    // --- Selection and clipboard ------------------------------------------

    fn has_selection(&self) -> bool {
        self.with_term(|term| {
            term.selection
                .as_ref()
                .is_some_and(|selection| !selection.is_empty())
        })
        .unwrap_or(false)
    }

    fn clear_selection(&self) {
        self.with_term(|term| term.selection = None);
        self.queue_draw();
    }

    /// Select the scrollback and the screen.
    pub fn select_all(&self) {
        self.with_term(|term| {
            let mut selection = Selection::new(
                SelectionType::Simple,
                Point::new(term.topmost_line(), Column(0)),
                Side::Left,
            );
            selection.update(
                Point::new(term.bottommost_line(), term.last_column()),
                Side::Right,
            );
            term.selection = Some(selection);
        });
        self.queue_draw();
    }

    /// The colours (`0xRRGGBB` foreground, background) the first cell showing
    /// `ch` is drawn with, as the painter derives them.
    #[must_use]
    pub fn colors_of(&self, ch: char) -> Option<(u32, u32)> {
        let palette = self.imp().palette.get();
        self.with_term(|term| {
            let mut content = term.renderable_content();
            let overrides = content.colors;
            content
                .display_iter
                .find(|indexed| indexed.cell.c == ch)
                .map(|indexed| {
                    let colors = palette.cell_colors(
                        indexed.cell.fg,
                        indexed.cell.bg,
                        indexed.cell.flags,
                        overrides,
                    );
                    (colors.visible_foreground(), colors.fill)
                })
        })
        .flatten()
    }

    /// The selected text.
    #[must_use]
    pub fn selected_text(&self) -> Option<String> {
        self.with_term(|term| term.selection_to_string())
            .flatten()
            .filter(|text| !text.is_empty())
    }

    /// Copy the selection to the clipboard.
    pub fn copy(&self) {
        if let Some(text) = self.selected_text() {
            self.clipboard().set_text(&text);
        }
    }

    fn copy_to_primary(&self) {
        if let Some(text) = self.selected_text() {
            self.primary_clipboard().set_text(&text);
        }
    }

    /// Store `text` as the program asked (OSC 52).
    pub fn store_clipboard(&self, text: &str, primary: bool) {
        if primary {
            self.primary_clipboard().set_text(text);
        } else {
            self.clipboard().set_text(text);
        }
    }

    /// Paste the clipboard text into the shell.
    pub fn paste(&self) {
        self.paste_from(&self.clipboard());
    }

    fn paste_primary(&self) {
        self.paste_from(&self.primary_clipboard());
    }

    fn paste_from(&self, clipboard: &gdk::Clipboard) {
        let weak = self.downgrade();
        clipboard.read_text_async(None::<&gio::Cancellable>, move |result| {
            if let (Some(view), Ok(Some(text))) = (weak.upgrade(), result) {
                view.paste_text(&text);
            }
        });
    }

    /// Paste `text`, in bracketed paste mode when the program asked for it.
    pub fn paste_text(&self, text: &str) {
        let bracketed = self.mode().contains(TermMode::BRACKETED_PASTE);
        self.scroll_to_bottom();
        self.send(paste_bytes(text, bracketed));
    }

    /// Scrollback and screen text.
    #[must_use]
    pub fn text(&self) -> Option<String> {
        self.with_term(|term| {
            let text = term.bounds_to_string(
                Point::new(term.topmost_line(), Column(0)),
                Point::new(term.bottommost_line(), term.last_column()),
            );
            text.trim_end().to_owned()
        })
    }
}

fn push_zero_width(text: &mut String, cell: &alacritty_terminal::term::cell::Cell) {
    if let Some(extra) = cell.zerowidth() {
        text.extend(extra.iter());
    }
}

/// The bytes that paste `text`: lines end with Enter (CR), and in bracketed
/// paste mode the text is wrapped in the paste markers, without any escape
/// character that could end it early.
#[must_use]
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        let mut bytes = b"\x1b[200~".to_vec();
        bytes.extend(normalized.replace('\x1b', "").as_bytes());
        bytes.extend_from_slice(b"\x1b[201~");
        bytes
    } else {
        normalized.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_ends_lines_with_enter_and_brackets_when_asked() {
        assert_eq!(paste_bytes("a\nb\r\nc", false), b"a\rb\rc");
        assert_eq!(
            paste_bytes("x\x1b[201~y", true),
            b"\x1b[200~x[201~y\x1b[201~"
        );
    }

    #[test]
    fn cells_are_clamped_to_the_screen() {
        assert_eq!(clamp_cell(-5.0, 80), 0);
        assert_eq!(clamp_cell(12.9, 80), 12);
        assert_eq!(clamp_cell(500.0, 80), 79);
    }

    #[test]
    fn padding_is_excluded_from_the_grid_and_the_pointer_mapping() {
        // 80 columns of 10 px need 800 px plus the padding on both sides.
        assert_eq!(cells_in(800 + 2 * PADDING, 10.0), 80);
        assert_eq!(cells_in(800 + 2 * PADDING - 1, 10.0), 79);
        assert_eq!(cells_in(1, 10.0), 0);
        // The padding strip maps to the first cell, the cell edge to the next.
        assert_eq!(cell_for(0.0, 10.0, 80), 0);
        assert_eq!(cell_for(f64::from(PADDING) + 9.9, 10.0, 80), 0);
        assert_eq!(cell_for(f64::from(PADDING) + 10.0, 10.0, 80), 1);
        assert_eq!(cell_for(5000.0, 10.0, 80), 79);
    }
}
