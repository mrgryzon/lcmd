//! Syntax highlighting and code completion for the Rhai editors: the script of the
//! multi-rename tool (a text view), the `[=expression]` parts of its masks and the
//! `{expression}` parts of the templates of custom columns (entries).
//!
//! The tokenizer, the completion logic and the description of the script API live
//! in `lcmd_core::script`; this module only colours text and shows the popup.
//!
//! - Highlighting uses text tags (text view) or Pango attributes (entries). The
//!   colours are read from the computed style of hidden probe labels (see
//!   `.rhai-colors` in `style.css`), so they are Adwaita named colours and follow
//!   the light and dark style.
//! - Completion is a popover with a list under the cursor. The editor keeps the
//!   focus: Ctrl+Space opens the list, a `.` or the second identifier character
//!   opens it by itself, Up/Down/Page Up/Page Down move, Enter or Tab insert,
//!   Escape closes it (and does not reach the dialog).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::script::{
    self, Completions, Context, EntrySample, Item, ItemKind, Token, TokenKind, highlight_mask,
    highlight_template, mask_completions_with, template_completions,
};
use lcmd_core::{Entry, property::PropertyDescriptor};
use libadwaita as adw;

use crate::i18n::{Fill, gettext};

/// Texts longer than this (bytes) are re-highlighted after a short pause.
const IMMEDIATE_LIMIT: usize = 2000;
const HIGHLIGHT_DELAY: Duration = Duration::from_millis(80);
/// Width of the completion list in pixels.
const POPUP_WIDTH: i32 = 400;
/// Frames to wait for Adwaita's own colours after a style change before giving up.
const STYLE_FRAMES: u32 = 120;
/// Rows moved by Page Up and Page Down.
const PAGE: i32 = 8;

/// What kind of text an editor holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Syntax {
    /// All of the text is Rhai code.
    Script,
    /// A rename mask: Rhai code only inside `[=…]`.
    Mask,
    /// A template: Rhai code only inside `{…}`.
    Template,
}

impl Syntax {
    fn tokens(self, text: &str) -> Vec<Token> {
        match self {
            Self::Script => script::highlight(text),
            Self::Mask => highlight_mask(text),
            Self::Template => highlight_template(text),
        }
    }

    fn completions(
        self,
        text: &str,
        cursor: usize,
        context: Context,
        sample: &EntrySample,
    ) -> Completions {
        match self {
            Self::Script => script::completions_with(text, cursor, context, sample),
            Self::Mask => mask_completions_with(text, cursor, context, sample),
            Self::Template => template_completions(text, cursor, sample),
        }
    }
}

/// The file the completions of an editor are about.
pub(crate) struct Sample {
    /// The properties its file system declares.
    pub declared: Arc<[PropertyDescriptor]>,
    pub entry: Option<Arc<Entry>>,
}

impl Default for Sample {
    fn default() -> Self {
        Self {
            declared: lcmd_core::property::no_descriptors(),
            entry: None,
        }
    }
}

type SampleSource = Box<dyn Fn() -> Sample>;

// ----- colours ---------------------------------------------------------------

/// The name a kind has in the style sheet and in text tag names; `None` for plain
/// names, which stay uncoloured.
pub(crate) fn kind_name(kind: TokenKind) -> Option<&'static str> {
    Some(match kind {
        TokenKind::Keyword => "keyword",
        TokenKind::String => "string",
        TokenKind::Number => "number",
        TokenKind::Comment => "comment",
        TokenKind::Operator => "operator",
        TokenKind::Function => "function",
        TokenKind::AppObject => "object",
        TokenKind::AppProperty => "property",
        TokenKind::Error => "error",
        TokenKind::Identifier => return None,
    })
}

const COLORED: [TokenKind; 9] = [
    TokenKind::Keyword,
    TokenKind::String,
    TokenKind::Number,
    TokenKind::Comment,
    TokenKind::Operator,
    TokenKind::Function,
    TokenKind::AppObject,
    TokenKind::AppProperty,
    TokenKind::Error,
];

/// The text tag name of a kind, as the buffer knows it.
pub(crate) fn tag_name(kind: TokenKind) -> Option<String> {
    kind_name(kind).map(|name| format!("rhai-{name}"))
}

/// The computed colours of the token kinds in the current style.
#[derive(Clone, Default, PartialEq)]
struct Palette {
    colors: HashMap<&'static str, gtk::gdk::RGBA>,
}

impl Palette {
    /// Reads the colours from probe labels styled by `style.css`.
    fn read() -> Self {
        let probe = gtk::Box::new(gtk::Orientation::Vertical, 0);
        probe.add_css_class("rhai-colors");
        if adw::StyleManager::default().is_dark() {
            probe.add_css_class("dark");
        }
        let mut colors = HashMap::new();
        for kind in COLORED {
            let Some(name) = kind_name(kind) else {
                continue;
            };
            let label = gtk::Label::new(None);
            label.add_css_class(&format!("rhai-{name}"));
            probe.append(&label);
            colors.insert(name, label.color());
        }
        Self { colors }
    }

    fn color(&self, kind: TokenKind) -> Option<gtk::gdk::RGBA> {
        self.colors.get(kind_name(kind)?).copied()
    }
}

/// A widget coordinate as whole pixels.
#[allow(clippy::cast_possible_truncation)]
fn pixels(value: f32) -> i32 {
    value.round() as i32
}

fn channel(value: f32) -> u16 {
    // The clamp keeps the cast in range.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let scaled = (value.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16;
    scaled
}

/// Calls `refresh` when the style changes until it reports that the colours changed.
/// Adwaita switches its own colours some time after `StyleManager` notifies, so the
/// check runs on the widget's frame clock (a bounded number of frames) instead of
/// after a fixed delay. `refresh` also runs when the widget is mapped.
pub(crate) fn follow_style(widget: &gtk::Widget, refresh: impl Fn() -> bool + 'static) {
    let refresh = Rc::new(refresh);
    let again = Rc::clone(&refresh);
    widget.connect_map(move |_| {
        again();
    });
    let weak = widget.downgrade();
    let skin = (Rc::clone(&refresh), weak.clone());
    crate::appearance::skins::on_change(move || {
        let (refresh, weak) = &skin;
        let alive = weak.upgrade().is_some();
        if alive {
            refresh();
        }
        alive
    });
    adw::StyleManager::default().connect_dark_notify(move |_| {
        let Some(widget) = weak.upgrade() else {
            return;
        };
        let refresh = Rc::clone(&refresh);
        let frames = Cell::new(0_u32);
        widget.add_tick_callback(move |_, _| {
            frames.set(frames.get() + 1);
            if refresh() || frames.get() >= STYLE_FRAMES {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    });
}

// ----- highlighting ----------------------------------------------------------

/// Re-colours a text view's buffer through text tags.
struct TagPainter {
    buffer: gtk::TextBuffer,
    syntax: Syntax,
    palette: RefCell<Palette>,
    pending: RefCell<Option<glib::SourceId>>,
}

impl TagPainter {
    fn new(widget: &gtk::Widget, buffer: &gtk::TextBuffer, syntax: Syntax) -> Rc<Self> {
        let painter = Rc::new(Self {
            buffer: buffer.clone(),
            syntax,
            palette: RefCell::new(Palette::read()),
            pending: RefCell::new(None),
        });
        painter.create_tags();
        painter.paint();
        let weak = Rc::downgrade(&painter);
        buffer.connect_changed(move |_| {
            if let Some(painter) = weak.upgrade() {
                painter.schedule();
            }
        });
        let weak = Rc::downgrade(&painter);
        follow_style(widget, move || {
            weak.upgrade().is_some_and(|painter| {
                let fresh = Palette::read();
                let changed = fresh != *painter.palette.borrow();
                if changed {
                    *painter.palette.borrow_mut() = fresh;
                    painter.create_tags();
                    painter.paint();
                }
                changed
            })
        });
        painter
    }

    /// Creates the tags once and sets their colours from the palette.
    fn create_tags(&self) {
        let table = self.buffer.tag_table();
        let palette = self.palette.borrow();
        for kind in COLORED {
            let Some(name) = tag_name(kind) else { continue };
            let tag = table.lookup(&name).unwrap_or_else(|| {
                let tag = gtk::TextTag::new(Some(&name));
                match kind {
                    TokenKind::Keyword => tag.set_weight(700),
                    TokenKind::Comment => tag.set_style(gtk::pango::Style::Italic),
                    TokenKind::Error => tag.set_underline(gtk::pango::Underline::Error),
                    _ => {}
                }
                table.add(&tag);
                tag
            });
            if let Some(color) = palette.color(kind) {
                tag.set_foreground_rgba(Some(&color));
                if kind == TokenKind::Error {
                    tag.set_underline_rgba(Some(&color));
                }
            }
        }
    }

    fn schedule(self: &Rc<Self>) {
        if let Some(source) = self.pending.borrow_mut().take() {
            source.remove();
        }
        let start = self.buffer.start_iter();
        if self
            .buffer
            .text(&start, &self.buffer.end_iter(), false)
            .len()
            <= IMMEDIATE_LIMIT
        {
            self.paint();
            return;
        }
        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_local_once(HIGHLIGHT_DELAY, move || {
            if let Some(painter) = weak.upgrade() {
                painter.pending.borrow_mut().take();
                painter.paint();
            }
        });
        *self.pending.borrow_mut() = Some(source);
    }

    fn paint(&self) {
        let (start, end) = self.buffer.bounds();
        let text = self.buffer.text(&start, &end, false);
        let table = self.buffer.tag_table();
        for kind in COLORED {
            if let Some(tag) = tag_name(kind).and_then(|name| table.lookup(&name)) {
                self.buffer.remove_tag(&tag, &start, &end);
            }
        }
        let mut byte = 0;
        let mut chars = 0;
        for token in self.syntax.tokens(&text) {
            let Some(tag) = tag_name(token.kind).and_then(|name| table.lookup(&name)) else {
                continue;
            };
            chars += text[byte..token.range.start].chars().count();
            let from = chars;
            chars += text[token.range.clone()].chars().count();
            byte = token.range.end;
            self.buffer.apply_tag(
                &tag,
                &self
                    .buffer
                    .iter_at_offset(i32::try_from(from).unwrap_or(i32::MAX)),
                &self
                    .buffer
                    .iter_at_offset(i32::try_from(chars).unwrap_or(i32::MAX)),
            );
        }
    }
}

/// Re-colours an entry's text through Pango attributes.
struct AttributePainter {
    /// Weak: the text holds the painter.
    text: glib::WeakRef<gtk::Text>,
    syntax: Syntax,
    palette: RefCell<Palette>,
}

impl AttributePainter {
    fn new(text: &gtk::Text, syntax: Syntax) -> Rc<Self> {
        let painter = Rc::new(Self {
            text: text.downgrade(),
            syntax,
            palette: RefCell::new(Palette::read()),
        });
        painter.paint();
        let weak = Rc::downgrade(&painter);
        text.connect_changed(move |_| {
            if let Some(painter) = weak.upgrade() {
                painter.paint();
            }
        });
        let weak = Rc::downgrade(&painter);
        follow_style(text.upcast_ref(), move || {
            weak.upgrade().is_some_and(|painter| {
                let fresh = Palette::read();
                let changed = fresh != *painter.palette.borrow();
                if changed {
                    *painter.palette.borrow_mut() = fresh;
                    painter.paint();
                }
                changed
            })
        });
        painter
    }

    fn paint(&self) {
        let Some(widget) = self.text.upgrade() else {
            return;
        };
        let text = widget.text();
        let list = gtk::pango::AttrList::new();
        let palette = self.palette.borrow();
        for token in self.syntax.tokens(&text) {
            let Some(color) = palette.color(token.kind) else {
                continue;
            };
            let mut attributes: Vec<gtk::pango::Attribute> = vec![
                gtk::pango::AttrColor::new_foreground(
                    channel(color.red()),
                    channel(color.green()),
                    channel(color.blue()),
                )
                .into(),
            ];
            match token.kind {
                TokenKind::Keyword => {
                    attributes
                        .push(gtk::pango::AttrInt::new_weight(gtk::pango::Weight::Bold).into());
                }
                TokenKind::Comment => {
                    attributes
                        .push(gtk::pango::AttrInt::new_style(gtk::pango::Style::Italic).into());
                }
                TokenKind::Error => {
                    attributes.push(
                        gtk::pango::AttrInt::new_underline(gtk::pango::Underline::Error).into(),
                    );
                }
                _ => {}
            }
            let (start, end) = (
                u32::try_from(token.range.start).unwrap_or(u32::MAX),
                u32::try_from(token.range.end).unwrap_or(u32::MAX),
            );
            for mut attribute in attributes {
                attribute.set_start_index(start);
                attribute.set_end_index(end);
                list.insert(attribute);
            }
        }
        widget.set_attributes(Some(&list));
    }
}

// ----- completion ------------------------------------------------------------

/// How the completion popup talks to an editor widget. Offsets are bytes of the
/// editor's text. The widget holds the popup, so nothing here may hold the widget.
type Replace = Box<dyn Fn(Range<usize>, &str)>;

struct Host {
    widget: glib::WeakRef<gtk::Widget>,
    text: Box<dyn Fn() -> String>,
    cursor: Box<dyn Fn() -> usize>,
    /// Replaces the byte range and puts the cursor after the new text.
    replace: Replace,
    /// The rectangle of the character at the byte offset, in widget coordinates.
    anchor: Box<dyn Fn(usize) -> gtk::gdk::Rectangle>,
}

/// The rows of the completion list: label and detail on one line, the documentation
/// below.
fn row_factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, object| {
        let Some(item) = object.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let name = gtk::Label::builder()
            .xalign(0.0)
            .css_classes(["monospace"])
            .build();
        let detail = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["dim-label", "caption", "monospace"])
            .build();
        let value = gtk::Label::builder()
            .xalign(1.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(20)
            .css_classes(["caption"])
            .build();
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        head.append(&name);
        head.append(&detail);
        head.append(&value);
        let doc = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["dim-label", "caption"])
            .build();
        let row = gtk::Box::new(gtk::Orientation::Vertical, 0);
        row.set_margin_top(3);
        row.set_margin_bottom(3);
        row.set_margin_start(6);
        row.set_margin_end(6);
        row.append(&head);
        row.append(&doc);
        item.set_child(Some(&row));
    });
    factory.connect_bind(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(entry) = list_item.item().and_downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        let Some(row) = list_item.child().and_downcast::<gtk::Box>() else {
            return;
        };
        let item = entry.borrow::<Item>();
        let (Some(head), Some(doc)) = (
            row.first_child().and_downcast::<gtk::Box>(),
            row.last_child().and_downcast::<gtk::Label>(),
        ) else {
            return;
        };
        let value = value_text(&item);
        let name = head.first_child().and_downcast::<gtk::Label>();
        let detail = name
            .as_ref()
            .and_then(gtk::Label::next_sibling)
            .and_downcast::<gtk::Label>();
        if let (Some(name), Some(detail), Some(shown)) =
            (name, detail, head.last_child().and_downcast::<gtk::Label>())
        {
            name.set_label(&item.label);
            detail.set_label(&item.detail);
            shown.set_label(value.as_deref().unwrap_or_default());
            shown.set_visible(value.is_some());
        }
        doc.set_label(&item.doc);
        doc.set_visible(!item.doc.is_empty());
        let mut description = if item.doc.is_empty() {
            // Translators: screen reader text of a completion; {label} is the name, {detail} its signature or type.
            gettext("{label}, {detail}").fill(&[("label", &item.label), ("detail", &item.detail)])
        } else {
            // Translators: screen reader text of a completion; {label} is the name, {detail} its signature or type, {doc} a short description.
            gettext("{label}, {detail}, {doc}").fill(&[
                ("label", &item.label),
                ("detail", &item.detail),
                ("doc", &item.doc),
            ])
        };
        if let Some(value) = value {
            // Translators: screen reader text of a completion; {description} is what it is, {value} what it gives for the current file.
            description = gettext("{description}, {value}")
                .fill(&[("description", &description), ("value", &value)]);
        }
        row.update_property(&[gtk::accessible::Property::Label(&description)]);
    });
    factory
}

/// What a completion row says about the value for the current file.
fn value_text(item: &Item) -> Option<String> {
    if item.missing {
        // Translators: shown in code completion for a property the file under the cursor does not have.
        return Some(gettext("no value"));
    }
    item.value.as_ref().map(|value| format!("= {value}"))
}

struct Completer {
    host: Host,
    syntax: Syntax,
    context: Context,
    source: RefCell<Option<SampleSource>>,
    scroller: gtk::ScrolledWindow,
    popover: gtk::Popover,
    list: gtk::ListView,
    store: gtk::gio::ListStore,
    selection: gtk::SingleSelection,
    /// Set by an insertion: the change it causes does not open the list again.
    suppress: Cell<bool>,
    refresh_queued: Cell<bool>,
    self_ref: std::rc::Weak<Self>,
}

impl Completer {
    fn new(host: Host, syntax: Syntax, context: Context) -> Rc<Self> {
        let store = gtk::gio::ListStore::new::<glib::BoxedAnyObject>();
        let selection = gtk::SingleSelection::new(Some(store.clone()));
        selection.set_autoselect(true);
        selection.set_can_unselect(false);
        let factory = row_factory();
        let list = gtk::ListView::new(Some(selection.clone()), Some(factory));
        list.set_single_click_activate(true);
        list.add_css_class("rhai-completion");
        list.set_focusable(false);
        list.update_property(&[gtk::accessible::Property::Label(&gettext("Completions"))]);
        let scroller = gtk::ScrolledWindow::builder()
            .child(&list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(240)
            .build();
        scroller.set_focusable(false);
        scroller.set_size_request(POPUP_WIDTH, -1);
        let popover = gtk::Popover::builder()
            .child(&scroller)
            .autohide(false)
            .has_arrow(false)
            .position(gtk::PositionType::Bottom)
            .halign(gtk::Align::Start)
            .focusable(false)
            .build();
        popover.add_css_class("menu");
        popover.update_property(&[gtk::accessible::Property::Label(&gettext("Completions"))]);
        Rc::new_cyclic(|self_ref| Self {
            self_ref: self_ref.clone(),
            host,
            syntax,
            context,
            source: RefCell::new(None),
            scroller: scroller.clone(),
            popover,
            list,
            store,
            selection,
            suppress: Cell::new(false),
            refresh_queued: Cell::new(false),
        })
    }

    /// Hooks the completer up to its widget; the widget owns it from then on.
    ///
    /// The popover hangs on `anchor`, which is the editor itself or, for a text
    /// view (which cannot hold foreign children), its scrolled window.
    fn install(self: &Rc<Self>, widget: &gtk::Widget, anchor: &gtk::Widget) {
        self.popover.set_parent(anchor);
        let popover = self.popover.clone();
        anchor.connect_destroy(move |_| popover.unparent());

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let owner = Rc::clone(self);
        keys.connect_key_pressed(move |_, key, _, modifiers| owner.key_pressed(key, modifiers));
        widget.add_controller(keys);

        let focus = gtk::EventControllerFocus::new();
        let weak = Rc::downgrade(self);
        focus.connect_leave(move |_| {
            if let Some(completer) = weak.upgrade() {
                completer.close();
            }
        });
        widget.add_controller(focus);

        let weak = Rc::downgrade(self);
        self.list.connect_activate(move |_, position| {
            if let Some(completer) = weak.upgrade() {
                completer.accept(Some(position));
            }
        });
    }

    fn is_open(&self) -> bool {
        self.popover.is_visible()
    }

    fn close(&self) {
        if self.popover.is_visible() {
            self.popover.popdown();
        }
    }

    fn key_pressed(
        &self,
        key: gtk::gdk::Key,
        modifiers: gtk::gdk::ModifierType,
    ) -> glib::Propagation {
        use gtk::gdk::{Key, ModifierType};
        let ctrl = modifiers.contains(ModifierType::CONTROL_MASK);
        let alt = modifiers.intersects(ModifierType::ALT_MASK | ModifierType::SUPER_MASK);
        if key == Key::space && ctrl && !alt && !modifiers.contains(ModifierType::SHIFT_MASK) {
            // A pending update must not close the list asked for.
            self.refresh_queued.set(false);
            self.refresh(true);
            return glib::Propagation::Stop;
        }
        if !self.is_open() || ctrl || alt {
            return glib::Propagation::Proceed;
        }
        // Keys can arrive faster than the list follows the text: act on the
        // list as it should be now, not on the one of a shorter word.
        if self.refresh_queued.replace(false) {
            self.refresh(false);
            if !self.is_open() {
                return glib::Propagation::Proceed;
            }
        }
        match key {
            Key::Escape => self.close(),
            Key::Down | Key::KP_Down => self.move_selection(1),
            Key::Up | Key::KP_Up => self.move_selection(-1),
            Key::Page_Down | Key::KP_Page_Down => self.move_selection(PAGE),
            Key::Page_Up | Key::KP_Page_Up => self.move_selection(-PAGE),
            Key::Return | Key::KP_Enter | Key::ISO_Enter | Key::Tab => self.accept(None),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    fn move_selection(&self, delta: i32) {
        let count = i64::from(self.selection.n_items());
        if count == 0 {
            return;
        }
        let current = i64::from(self.selection.selected());
        let last = count - 1;
        let target = current + i64::from(delta);
        // One step wraps around; a page stops at the ends.
        let target = if delta.abs() == 1 {
            target.rem_euclid(count)
        } else {
            target.clamp(0, last)
        };
        let position = u32::try_from(target).unwrap_or(0);
        self.selection.set_selected(position);
        self.list
            .scroll_to(position, gtk::ListScrollFlags::NONE, None);
    }

    /// A change of the text or the cursor: opens, updates or closes the list.
    fn changed(self: &Rc<Self>) {
        if self.suppress.get() {
            return;
        }
        let focused = self
            .host
            .widget
            .upgrade()
            .is_some_and(|widget| widget.has_focus());
        if (!focused && !self.is_open()) || self.refresh_queued.replace(true) {
            return;
        }
        // The cursor has not moved to its final place while the text changes.
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            // Unless a key has brought the list up to date meanwhile.
            if let Some(completer) = weak.upgrade()
                && completer.refresh_queued.replace(false)
            {
                completer.refresh(false);
            }
        });
    }

    fn compute(&self) -> (String, Completions) {
        let text = (self.host.text)();
        let cursor = (self.host.cursor)().min(text.len());
        let sample = self
            .source
            .borrow()
            .as_ref()
            .map_or_else(Sample::default, |source| source());
        let formatter = crate::panel::custom_columns::engine().time_formatter();
        let result = self.syntax.completions(
            &text,
            cursor,
            self.context,
            &EntrySample {
                declared: &sample.declared,
                entry: sample.entry.as_deref(),
                formatter: Some(&**formatter),
            },
        );
        (text, result)
    }

    /// Shows the list for the cursor, or closes it when there is nothing to offer.
    /// `explicit` (Ctrl+Space) shows it even for an empty word.
    fn refresh(&self, explicit: bool) {
        let (text, result) = self.compute();
        let cursor = (self.host.cursor)().min(text.len());
        let word = &text[result.replace.clone()];
        let typed = text[result.replace.start..cursor.max(result.replace.start)]
            .chars()
            .count();
        let before = text[..result.replace.start].trim_end();
        let after_dot = before.ends_with('.') && !before.ends_with("..");
        let wanted = explicit || typed >= 2 || after_dot || before.ends_with("[\"");
        // A word typed in full, with nothing longer to offer but properties that
        // merely contain it.
        let only_exact = result.items.split_first().is_some_and(|(first, rest)| {
            first.label == word && rest.iter().all(|item| item.label.starts_with("entry["))
        });
        if result.items.is_empty() || !wanted || (only_exact && !explicit) {
            self.close();
            return;
        }
        let Some(widget) = self.host.widget.upgrade() else {
            return;
        };
        let previous = self.selected_label();
        self.store.remove_all();
        for item in &result.items {
            self.store.append(&glib::BoxedAnyObject::new(item.clone()));
        }
        let position = previous
            .and_then(|label| result.items.iter().position(|item| item.label == label))
            .map_or(0, |index| u32::try_from(index).unwrap_or(0));
        self.selection.set_selected(position);
        self.list
            .scroll_to(position, gtk::ListScrollFlags::NONE, None);
        // Not wider than a narrow window.
        let room = widget.root().map_or(POPUP_WIDTH, |root| root.width() - 32);
        self.scroller
            .set_size_request(room.clamp(200, POPUP_WIDTH), -1);
        let rectangle = (self.host.anchor)(result.replace.start);
        self.popover.set_pointing_to(Some(&rectangle));
        if !self.popover.is_visible() && widget.is_mapped() {
            self.popover.popup();
        }
    }

    fn selected_label(&self) -> Option<String> {
        let entry = self
            .selection
            .selected_item()
            .and_downcast::<glib::BoxedAnyObject>()?;
        Some(entry.borrow::<Item>().label.clone())
    }

    /// Inserts the item at `position` (the selected one when `None`).
    fn accept(&self, position: Option<u32>) {
        let position = position.unwrap_or_else(|| self.selection.selected());
        let Some(entry) = self
            .store
            .item(position)
            .and_downcast::<glib::BoxedAnyObject>()
        else {
            self.close();
            return;
        };
        let label = entry.borrow::<Item>().label.clone();
        // The text may have changed since the list was built: use fresh ranges.
        let (_, fresh) = self.compute();
        let Some(item) = fresh.items.iter().find(|item| item.label == label) else {
            self.close();
            return;
        };
        // The edit changes the text (twice, as a text view deletes, then inserts): the
        // changes must not open the list again.
        self.suppress.set(true);
        (self.host.replace)(fresh.replace.clone(), &item.insert);
        self.close();
        let weak = self.self_ref.clone();
        glib::idle_add_local_once(move || {
            if let Some(completer) = weak.upgrade() {
                completer.suppress.set(false);
            }
        });
        if let Some(widget) = self.host.widget.upgrade() {
            // Grabbing the focus of a text field selects all of it, and the
            // next key would replace the whole mask or template.
            match widget.downcast_ref::<gtk::Text>() {
                Some(text) => {
                    text.grab_focus_without_selecting();
                }
                None => {
                    widget.grab_focus();
                }
            }
        }
    }
}

/// The kind of an item as a short word, for tests and tooltips.
#[allow(dead_code)]
pub(crate) fn kind_label(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Variable => "variable",
        ItemKind::Property => "property",
        ItemKind::Function => "function",
        ItemKind::Keyword => "keyword",
        ItemKind::Method => "method",
    }
}

// ----- attaching ---------------------------------------------------------------

/// What an attached editor exposes to tests.
#[derive(Clone)]
pub(crate) struct Attached {
    #[cfg_attr(not(test), allow(dead_code))]
    completer: Rc<Completer>,
}

impl Attached {
    /// Where the completions take the file and its properties from.
    pub(crate) fn set_source(&self, source: impl Fn() -> Sample + 'static) {
        *self.completer.source.borrow_mut() = Some(Box::new(source));
    }

    /// Whether the completion list is showing.
    #[cfg(test)]
    pub(crate) fn popup_open(&self) -> bool {
        self.completer.is_open()
    }

    /// The value text shown for the item `label`.
    #[cfg(test)]
    pub(crate) fn value(&self, label: &str) -> Option<String> {
        (0..self.completer.store.n_items())
            .filter_map(|index| {
                self.completer
                    .store
                    .item(index)
                    .and_downcast::<glib::BoxedAnyObject>()
            })
            .find(|entry| entry.borrow::<Item>().label == label)
            .and_then(|entry| value_text(&entry.borrow::<Item>()))
    }

    /// The popup widget, for screenshots.
    #[cfg(test)]
    pub(crate) fn popover(&self) -> gtk::Popover {
        self.completer.popover.clone()
    }

    /// The labels of the shown items, in order.
    #[cfg(test)]
    pub(crate) fn labels(&self) -> Vec<String> {
        (0..self.completer.store.n_items())
            .filter_map(|index| {
                let entry = self
                    .completer
                    .store
                    .item(index)
                    .and_downcast::<glib::BoxedAnyObject>()?;
                Some(entry.borrow::<Item>().label.clone())
            })
            .collect()
    }
}

fn byte_of_char(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map_or(text.len(), |(index, _)| index)
}

fn chars_before(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].chars().count()
}

/// Highlights and completes the Rhai script in `view`.
pub(crate) fn attach_script(view: &gtk::TextView, context: Context) -> Attached {
    let buffer = view.buffer();
    let painter = TagPainter::new(view.upcast_ref(), &buffer, Syntax::Script);
    let weak_view = view.downgrade();
    let host = Host {
        widget: view.clone().upcast::<gtk::Widget>().downgrade(),
        text: Box::new({
            let buffer = buffer.clone();
            move || {
                buffer
                    .text(&buffer.start_iter(), &buffer.end_iter(), false)
                    .to_string()
            }
        }),
        cursor: Box::new({
            let buffer = buffer.clone();
            move || {
                let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
                let chars = usize::try_from(buffer.cursor_position()).unwrap_or(0);
                byte_of_char(&text, chars)
            }
        }),
        replace: Box::new({
            let buffer = buffer.clone();
            move |range, insert| {
                let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
                let from = i32::try_from(chars_before(&text, range.start)).unwrap_or(0);
                let to = i32::try_from(chars_before(&text, range.end)).unwrap_or(0);
                let mut start = buffer.iter_at_offset(from);
                let mut end = buffer.iter_at_offset(to);
                buffer.delete(&mut start, &mut end);
                let mut at = buffer.iter_at_offset(from);
                buffer.insert(&mut at, insert);
            }
        }),
        anchor: Box::new({
            let buffer = buffer.clone();
            move |byte| {
                let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
                let chars = i32::try_from(chars_before(&text, byte)).unwrap_or(0);
                let iter = buffer.iter_at_offset(chars);
                let Some(view) = weak_view.upgrade() else {
                    return gtk::gdk::Rectangle::new(0, 0, 1, 1);
                };
                let location = view.iter_location(&iter);
                let (x, y) = view.buffer_to_window_coords(
                    gtk::TextWindowType::Widget,
                    location.x(),
                    location.y(),
                );
                // The popover hangs on the parent of the view.
                let origin = view
                    .parent()
                    .and_then(|parent| {
                        view.compute_point(&parent, &gtk::graphene::Point::new(0.0, 0.0))
                    })
                    .map_or((0, 0), |point| (pixels(point.x()), pixels(point.y())));
                gtk::gdk::Rectangle::new(x + origin.0, y + origin.1, 1, location.height().max(1))
            }
        }),
    };
    let completer = Completer::new(host, Syntax::Script, context);
    let anchor = view.parent().unwrap_or_else(|| view.clone().upcast());
    completer.install(view.upcast_ref(), &anchor);
    let weak = Rc::downgrade(&completer);
    buffer.connect_changed(move |_| {
        if let Some(completer) = weak.upgrade() {
            completer.changed();
        }
    });
    let weak = Rc::downgrade(&completer);
    buffer.connect_cursor_position_notify(move |_| {
        if let Some(completer) = weak.upgrade()
            && completer.is_open()
        {
            completer.changed();
        }
    });
    // The painter is owned by the buffer's signal handlers (weakly); keep it alive
    // with the view.
    let keep = painter;
    view.connect_destroy(move |_| {
        let _ = &keep;
    });
    Attached { completer }
}

/// Highlights and completes the `[=expression]` parts of the mask in `editable` (an
/// entry or an entry row).
pub(crate) fn attach_mask(
    editable: &impl IsA<gtk::Editable>,
    context: Context,
) -> Option<Attached> {
    attach_entry(editable, Syntax::Mask, context)
}

/// Highlights and completes the `{expression}` parts of the template in `editable`.
pub(crate) fn attach_template(editable: &impl IsA<gtk::Editable>) -> Option<Attached> {
    attach_entry(editable, Syntax::Template, Context::Entry)
}

fn attach_entry(
    editable: &impl IsA<gtk::Editable>,
    syntax: Syntax,
    context: Context,
) -> Option<Attached> {
    let text = editable
        .clone()
        .upcast::<gtk::Editable>()
        .delegate()
        .and_then(|delegate| delegate.downcast::<gtk::Text>().ok())
        .or_else(|| {
            editable
                .clone()
                .upcast::<gtk::Editable>()
                .downcast::<gtk::Text>()
                .ok()
        })?;
    let painter = AttributePainter::new(&text, syntax);
    let host = Host {
        widget: text.clone().upcast::<gtk::Widget>().downgrade(),
        text: Box::new({
            let text = text.downgrade();
            move || {
                text.upgrade()
                    .map_or_else(String::new, |text| text.text().to_string())
            }
        }),
        cursor: Box::new({
            let text = text.downgrade();
            move || {
                let Some(text) = text.upgrade() else {
                    return 0;
                };
                let current = text.text();
                byte_of_char(&current, usize::try_from(text.position()).unwrap_or(0))
            }
        }),
        replace: Box::new({
            let text = text.downgrade();
            move |range, insert| {
                let Some(text) = text.upgrade() else {
                    return;
                };
                let current = text.text();
                let from = i32::try_from(chars_before(&current, range.start)).unwrap_or(0);
                let to = i32::try_from(chars_before(&current, range.end)).unwrap_or(0);
                text.delete_text(from, to);
                let mut position = from;
                text.insert_text(insert, &mut position);
                text.set_position(position);
            }
        }),
        anchor: Box::new({
            let text = text.downgrade();
            move |byte| {
                let Some(text) = text.upgrade() else {
                    return gtk::gdk::Rectangle::new(0, 0, 1, 1);
                };
                let current = text.text();
                let chars = chars_before(&current, byte);
                let (strong, _) = text.compute_cursor_extents(chars);
                gtk::gdk::Rectangle::new(
                    pixels(strong.x()),
                    pixels(strong.y()),
                    1,
                    pixels(strong.height()).max(1),
                )
            }
        }),
    };
    let completer = Completer::new(host, syntax, context);
    completer.install(text.upcast_ref(), text.upcast_ref());
    let weak = Rc::downgrade(&completer);
    text.connect_changed(move |_| {
        if let Some(completer) = weak.upgrade() {
            completer.changed();
        }
    });
    let weak = Rc::downgrade(&completer);
    text.connect_notify_local(Some("cursor-position"), move |_, _| {
        if let Some(completer) = weak.upgrade()
            && completer.is_open()
        {
            completer.changed();
        }
    });
    let keep = painter;
    text.connect_destroy(move |_| {
        let _ = &keep;
    });
    Some(Attached { completer })
}

/// The colour the current style gives a token kind (for tests).
#[cfg(test)]
pub(crate) fn current_color(kind: TokenKind) -> Option<gtk::gdk::RGBA> {
    Palette::read().color(kind)
}
