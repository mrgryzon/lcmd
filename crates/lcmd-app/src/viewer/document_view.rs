//! The rendered view of a document: a list of the blocks of
//! `lcmd_core::viewer::markdown`, whose widgets are built only for the rows in
//! view. Nothing is loaded from anywhere but the document's own folder.

mod columns;
mod markup;
mod page;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::PoisonError;

use gtk::prelude::*;
use lcmd_core::CancelToken;
use lcmd_core::viewer::markdown::{Align, Block, BlockKind, Cut, Document, Inline, Marker};
use lcmd_core::viewer::preview::{LinkTarget, link_target, read_picture};
use lcmd_core::viewer::selection::Selection;
use lcmd_core::viewer::syntax::Span;

use self::columns::ColumnsLayout;
use self::markup::markup;
use self::page::PageLayout;
use crate::appearance::font_settings::{FontTarget, VIEWER_CLASS, active};
use crate::i18n::{Fill, gettext};
use crate::viewer::pictures;
use crate::viewer::viewer_widget::selection::place;
use lcmd_core::fonts::FontSpec;

/// Pictures are decoded to at most this many pixels on a side.
const PICTURE_EDGE: i32 = 2048;
/// Pixels of the pictures kept decoded for rows scrolled back to.
const CACHED_PIXELS: i64 = 32_000_000;
const MAX_PICTURE_BYTES: u64 = 64 * 1024 * 1024;
/// Indentation of one level of lists and quotes.
const INDENT: i32 = 24;
/// Opacity (percent) of the background of inline code, outside links and in
/// them: fainter there, as the accent colour of a skin is only just readable
/// on a darker background.
const CODE_TINTS: [u8; 2] = [8, 3];
const CODE_TINTS_HIGH: [u8; 2] = [16, 8];

/// Sets the attributes of the syntax colours of a code block.
pub(crate) type Colors = Rc<dyn Fn(&gtk::pango::AttrList, &[Span])>;

#[derive(Default)]
struct Pictures {
    /// Decoded (or refused) pictures by target.
    known: HashMap<String, Option<gtk::gdk::Texture>>,
    order: VecDeque<String>,
    pixels: i64,
    loading: HashSet<String>,
    /// The boxes that wait for a target.
    waiting: HashMap<String, Vec<(glib::WeakRef<gtk::Box>, String)>>,
}

struct State {
    document: RefCell<Rc<Document>>,
    /// The folder pictures are read from: of local documents only.
    folder: Option<PathBuf>,
    pictures: RefCell<Pictures>,
    cancel: RefCell<CancelToken>,
    colors: Colors,
    /// Tells the user something (the target of a link that opens nothing).
    say: Box<dyn Fn(&str)>,
    /// A jump that waits for the list to be laid out: the number of the last.
    jumps: Cell<u64>,
}

#[derive(Clone)]
pub(crate) struct DocumentView {
    scroll: gtk::ScrolledWindow,
    list: gtk::ListView,
    store: gtk::StringList,
    state: Rc<State>,
}

/// Web and mail addresses are opened in the default program; `failed` says
/// that it did not work.
#[cfg(not(test))]
fn open_address(address: &str, failed: impl FnOnce(&str) + 'static) {
    lcmd_gio::default_open::launch_web_address_async(address, None, move |result| {
        if let Err(error) = result {
            failed(error.message());
        }
    });
}

/// Tests never open anything: they look at what would have been opened.
#[cfg(test)]
fn open_address(address: &str, _failed: impl FnOnce(&str) + 'static) {
    OPENED.with(|opened| opened.borrow_mut().push(address.to_owned()));
}

#[cfg(test)]
thread_local! {
    pub(crate) static OPENED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

impl DocumentView {
    pub(crate) fn new(folder: Option<PathBuf>, colors: Colors, say: Box<dyn Fn(&str)>) -> Self {
        let state = Rc::new(State {
            document: RefCell::default(),
            folder,
            pictures: RefCell::default(),
            cancel: RefCell::new(CancelToken::default()),
            colors,
            say,
            jumps: Cell::new(0),
        });
        let store = gtk::StringList::new(&[]);
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                // The rows stay focusable: Tab reaches the links through them.
                item.set_activatable(false);
                item.set_selectable(false);
                let holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
                holder.set_layout_manager(Some(PageLayout::new()));
                holder.append(&gtk::Box::new(gtk::Orientation::Horizontal, 0));
                item.set_child(Some(&holder));
            }
        });
        let list = gtk::ListView::new(None::<gtk::NoSelection>, Some(factory.clone()));
        let weak = Rc::downgrade(&state);
        let weak_list = list.downgrade();
        let weak_store = store.downgrade();
        factory.connect_bind(move |_, item| {
            let (Some(item), Some(state), Some(list), Some(store)) = (
                item.downcast_ref::<gtk::ListItem>(),
                weak.upgrade(),
                weak_list.upgrade(),
                weak_store.upgrade(),
            ) else {
                return;
            };
            let Some(holder) = item.child().and_downcast::<gtk::Box>() else {
                return;
            };
            let view = DocumentView {
                scroll: list
                    .parent()
                    .and_downcast::<gtk::ScrolledWindow>()
                    .unwrap_or_default(),
                list,
                store,
                state,
            };
            view.bind(&holder, item.position() as usize);
        });
        list.set_model(Some(&gtk::NoSelection::new(Some(store.clone()))));
        list.add_css_class("document-view");
        // Else rows are as low as they can be made: a picture, which can
        // shrink, would get no height at all.
        list.set_vscroll_policy(gtk::ScrollablePolicy::Natural);
        crate::a11y::name_list(&list, &gettext("Document"));
        let scroll = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&list)
            .build();
        scroll.set_widget_name("viewer-document-scroll");
        Self {
            scroll,
            list,
            store,
            state,
        }
    }

    pub(crate) fn widget(&self) -> &gtk::ScrolledWindow {
        &self.scroll
    }

    /// Moves the focus from the view as a whole into its rows, from where Tab
    /// goes on to the links; false when the focus is not on the view.
    pub(crate) fn enter_rows(&self) -> bool {
        self.scroll.is_focus() && self.list.grab_focus()
    }

    /// Whether a document is shown.
    pub(crate) fn is_loaded(&self) -> bool {
        self.store.n_items() > 0
    }

    /// The selected text of the document, for the clipboard.
    pub(crate) fn text_between(&self, selection: Selection) -> String {
        self.state.document.borrow().text_between(selection)
    }

    /// Why the shown document is not complete.
    pub(crate) fn cuts(&self) -> Vec<Cut> {
        self.state.document.borrow().cuts.clone()
    }

    /// Shows `document` with the block of the source line `line` on top.
    pub(crate) fn show(&self, document: Document, line: u64) {
        let rows = document.blocks.len() + usize::from(!document.cuts.is_empty());
        self.state.document.replace(Rc::new(document));
        self.store.splice(0, self.store.n_items(), &vec![""; rows]);
        self.jump_to_line(line);
    }

    /// Forgets the document.
    pub(crate) fn clear(&self) {
        self.state.cancel.replace(CancelToken::default()).cancel();
        self.state.jumps.set(self.state.jumps.get() + 1);
        self.store.splice(0, self.store.n_items(), &[]);
        self.state.document.replace(Rc::default());
        self.state.pictures.replace(Pictures::default());
    }

    /// Draws the rows that exist again (the colours changed); the view stays
    /// where it is.
    pub(crate) fn rebind(&self) {
        for item in std::iter::successors(self.list.first_child(), WidgetExt::next_sibling) {
            if let Some(holder) = item.first_child().and_downcast::<gtk::Box>()
                && let Some(index) = block_index(&holder)
            {
                self.bind(&holder, index);
            }
        }
    }

    /// Stops reading pictures (the viewer closes).
    pub(crate) fn cancel(&self) {
        self.state.cancel.borrow().cancel();
    }

    /// The row widgets on screen with their tops relative to the view.
    fn shown_rows(&self) -> impl Iterator<Item = (usize, f32, f32)> + '_ {
        std::iter::successors(self.list.first_child(), WidgetExt::next_sibling).filter_map(|item| {
            if !item.is_mapped() {
                return None;
            }
            let index = item
                .first_child()?
                .widget_name()
                .strip_prefix("document-block-")?
                .parse()
                .ok()?;
            let bounds = item.compute_bounds(&self.scroll)?;
            Some((index, bounds.y(), bounds.y() + bounds.height()))
        })
    }

    /// The source line of the block at the top of the view.
    pub(crate) fn top_line(&self) -> Option<u64> {
        let (index, ..) = self
            .shown_rows()
            .filter(|(_, _, bottom)| *bottom > 1.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))?;
        let document = self.state.document.borrow();
        let block = document
            .blocks
            .get(index)
            .or_else(|| document.blocks.last());
        block.map(|block| u64::from(block.line))
    }

    /// Scrolls the block nearest to the source line `line` to the top.
    pub(crate) fn jump_to_line(&self, line: u64) {
        let block = self.state.document.borrow().block_at_line(line);
        self.jump(block);
    }

    /// Scrolls the block `block` to the top.
    pub(crate) fn jump(&self, block: usize) {
        let jump = self.state.jumps.get() + 1;
        self.state.jumps.set(jump);
        let Ok(position) = u32::try_from(block) else {
            return;
        };
        if position >= self.store.n_items() {
            return;
        }
        self.list
            .scroll_to(position, gtk::ListScrollFlags::NONE, None);
        // The list brings the row into view, not to the top: the rest follows
        // once it is laid out. The view is held weakly: a callback of a view
        // that is never drawn again must not keep it alive.
        let (list, state, store) = (
            self.list.downgrade(),
            Rc::downgrade(&self.state),
            self.store.downgrade(),
        );
        let tries = Cell::new(0);
        self.scroll.add_tick_callback(move |scroll, _| {
            tries.set(tries.get() + 1);
            let (Some(list), Some(state), Some(store)) =
                (list.upgrade(), state.upgrade(), store.upgrade())
            else {
                return glib::ControlFlow::Break;
            };
            if state.jumps.get() != jump || tries.get() > 30 {
                return glib::ControlFlow::Break;
            }
            let view = DocumentView {
                scroll: scroll.clone(),
                list,
                store,
                state,
            };
            let adjustment = view.scroll.vadjustment();
            let Some((_, top, _)) = view.shown_rows().find(|(index, ..)| *index == block) else {
                view.list
                    .scroll_to(position, gtk::ListScrollFlags::NONE, None);
                return glib::ControlFlow::Continue;
            };
            let end = adjustment.upper() - adjustment.page_size();
            // A few frames, as heights measured on the way move the row.
            if top.abs() < 1.0 || tries.get() > 3 && adjustment.value() >= end - 0.5 {
                return glib::ControlFlow::Break;
            }
            adjustment.set_value(adjustment.value() + f64::from(top));
            glib::ControlFlow::Continue
        });
    }

    /// Home and End.
    pub(crate) fn jump_to_end(&self) {
        self.state.jumps.set(self.state.jumps.get() + 1);
        if let Some(last) = self.store.n_items().checked_sub(1) {
            self.list.scroll_to(last, gtk::ListScrollFlags::NONE, None);
        }
    }

    /// The user scrolls: a jump still going on ends.
    pub(crate) fn stop_jump(&self) {
        self.state.jumps.set(self.state.jumps.get() + 1);
    }

    fn bind(&self, holder: &gtk::Box, index: usize) {
        let Some(row) = holder.first_child().and_downcast::<gtk::Box>() else {
            return;
        };
        while let Some(child) = row.first_child() {
            row.remove(&child);
        }
        holder.set_widget_name(&format!("document-block-{index}"));
        self.mark_links();
        let document = self.state.document.borrow().clone();
        if let Some(page) = holder.layout_manager().and_downcast::<PageLayout>() {
            let rows = document.blocks.len() + usize::from(!document.cuts.is_empty());
            page.set_ends(index == 0, index + 1 == rows);
        }
        let Some(block) = document.blocks.get(index) else {
            let notice = notice(&document.cuts);
            notice.set_margin_top(12);
            row.append(&notice);
            return;
        };
        let top = match &block.kind {
            _ if index == 0 || block.joined => 0,
            BlockKind::Heading { level: 1 | 2, .. } => 24,
            BlockKind::Heading { .. } => 20,
            BlockKind::Row { header: false, .. } => 0,
            _ if block.indent > 0 => 4,
            _ => 12,
        };
        // A quote bar goes on from the block before without a gap.
        let quoted = index
            .checked_sub(1)
            .and_then(|at| document.blocks.get(at))
            .map_or(0, |before| before.quote);
        for level in 0..block.quote {
            let bar = gtk::Separator::new(gtk::Orientation::Vertical);
            bar.add_css_class("document-quote");
            bar.set_margin_top(if level < quoted { 0 } else { top });
            row.append(&bar);
        }
        if block.indent > 0 {
            let marker = marker(block);
            marker.set_margin_top(top);
            row.append(&marker);
        }
        let content = self.content(&document, index);
        content.set_hexpand(true);
        content.set_margin_top(top);
        if block.quote > 0 {
            content.add_css_class("document-quoted");
        }
        row.append(&content);
    }

    /// Underlines the links where their colour alone would not tell them from
    /// the text.
    fn mark_links(&self) {
        #[allow(deprecated)] // Named theme colors require StyleContext on GTK 4.14.
        let accent = self.list.style_context().lookup_color("accent_color");
        let text = self.list.color();
        let alike = accent.is_some_and(|accent| {
            (accent.red() - text.red()).abs()
                + (accent.green() - text.green()).abs()
                + (accent.blue() - text.blue()).abs()
                < 0.4
        });
        if alike || libadwaita::StyleManager::default().is_high_contrast() {
            self.list.add_css_class("document-underline");
        } else {
            self.list.remove_css_class("document-underline");
        }
    }

    /// The backgrounds of inline code, outside links and in them: tints of
    /// the text colour, as Pango markup takes no named colours.
    fn code_tints(&self) -> [String; 2] {
        let color = self.list.color();
        let [red, green, blue] = [color.red(), color.green(), color.blue()]
            // In the range of a byte.
            .map(|channel| {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let byte = (channel.clamp(0.0, 1.0) * 255.0).round() as u8;
                byte
            });
        let alphas = if libadwaita::StyleManager::default().is_high_contrast() {
            CODE_TINTS_HIGH
        } else {
            CODE_TINTS
        };
        alphas.map(|alpha| {
            format!("background=\"#{red:02x}{green:02x}{blue:02x}\" background_alpha=\"{alpha}%\"")
        })
    }

    fn content(&self, document: &Document, index: usize) -> gtk::Widget {
        let block = &document.blocks[index];
        // The block goes on in the next row.
        let goes_on = document.blocks.get(index + 1).is_some_and(|next| {
            next.joined && std::mem::discriminant(&next.kind) == std::mem::discriminant(&block.kind)
        });
        match &block.kind {
            BlockKind::Paragraph(runs) => {
                let label = self.label(runs, gtk::AccessibleRole::Label);
                label.set_widget_name(&place(index as u64, 0));
                label.upcast()
            }
            BlockKind::Heading { level, text } => {
                let label = self.label(text, gtk::AccessibleRole::Heading);
                label.add_css_class(match level {
                    1 => "document-heading-1",
                    2 => "document-heading-2",
                    3 => "document-heading-3",
                    _ => "document-heading-4",
                });
                label.update_property(&[gtk::accessible::Property::Level(i32::from(*level))]);
                label.set_widget_name(&place(index as u64, 0));
                label.upcast()
            }
            BlockKind::Code { text, spans, whole } => {
                let attributes = gtk::pango::AttrList::new();
                (self.state.colors)(&attributes, spans);
                let label = plain_label(text);
                label.set_attributes(Some(&attributes));
                label.set_widget_name(&place(index as u64, 0));
                let code = code_box(&label, block.joined, goes_on);
                let head = (0..=index)
                    .rev()
                    .find(|&at| !document.blocks[at].joined)
                    .unwrap_or(0);
                if block.joined || goes_on {
                    self.show_copy_on_hover(&code, head);
                }
                if block.joined {
                    code
                } else {
                    with_copy_button(&code, whole.as_deref().unwrap_or(text))
                }
            }
            BlockKind::Html(html) => {
                let label = plain_label(html);
                label.add_css_class("dim-label");
                label.set_widget_name(&place(index as u64, 0));
                code_box(&label, block.joined, goes_on)
            }
            BlockKind::Row {
                cells,
                header,
                columns,
            } => {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                row.set_layout_manager(Some(ColumnsLayout::new(&columns.widths)));
                row.add_css_class("document-row");
                if *header {
                    row.add_css_class("header");
                }
                let mut base = 0;
                for (cell, align) in cells.iter().zip(&columns.aligns) {
                    let label = self.label(cell, gtk::AccessibleRole::Label);
                    label.set_widget_name(&place(index as u64, base));
                    base += label.text().len() + 1;
                    let (x, justify) = match align {
                        Align::Start => (0.0, gtk::Justification::Left),
                        Align::Center => (0.5, gtk::Justification::Center),
                        Align::End => (1.0, gtk::Justification::Right),
                    };
                    label.set_xalign(x);
                    label.set_justify(justify);
                    label.set_yalign(0.0);
                    if *header {
                        label.add_css_class("heading");
                    }
                    label.add_css_class("document-cell");
                    row.append(&label);
                }
                row.upcast()
            }
            BlockKind::Rule => {
                let rule = gtk::Separator::new(gtk::Orientation::Horizontal);
                rule.add_css_class("document-rule");
                rule.upcast()
            }
            BlockKind::Picture { target, alt, link } => self.picture(target, alt, link.as_deref()),
        }
    }

    /// A selectable, wrapping label with the text and its links.
    fn label(&self, runs: &Inline, role: gtk::AccessibleRole) -> gtk::Label {
        let label = gtk::Label::builder().accessible_role(role).build();
        wrapping(&label);
        let family = active(FontTarget::Viewer)
            .filter(|spec| !spec.is_system_default())
            .unwrap_or_else(|| FontSpec::new("monospace", None))
            .family_list(true);
        label.set_markup(&markup(runs, &family, &self.code_tints()));
        self.connect_links(&label);
        label
    }

    fn connect_links(&self, label: &gtk::Label) {
        let state = Rc::downgrade(&self.state);
        let (list, scroll, store) = (
            self.list.downgrade(),
            self.scroll.downgrade(),
            self.store.downgrade(),
        );
        label.connect_activate_link(move |_, target| {
            let (Some(state), Some(list), Some(scroll), Some(store)) = (
                state.upgrade(),
                list.upgrade(),
                scroll.upgrade(),
                store.upgrade(),
            ) else {
                return glib::Propagation::Stop;
            };
            let view = DocumentView {
                scroll,
                list,
                store,
                state,
            };
            view.follow(target);
            // GTK never opens anything itself.
            glib::Propagation::Stop
        });
    }

    /// Shows the copy button of the block starting in row `head` while the
    /// pointer is over `piece`, one of its later rows.
    fn show_copy_on_hover(&self, piece: &gtk::Widget, head: usize) {
        let motion = gtk::EventControllerMotion::new();
        let list = self.list.downgrade();
        let show = move |shown: bool| {
            let Some(list) = list.upgrade() else { return };
            let name = format!("document-block-{head}");
            let button = std::iter::successors(list.first_child(), WidgetExt::next_sibling)
                .filter_map(|item| item.first_child())
                .find(|holder| holder.widget_name() == name)
                .and_then(|holder| copy_button_in(&holder));
            if let Some(button) = button {
                if shown {
                    button.add_css_class("shown");
                } else {
                    button.remove_css_class("shown");
                }
            }
        };
        let enter = show.clone();
        motion.connect_enter(move |_, _, _| enter(true));
        motion.connect_leave(move |_| show(false));
        piece.add_controller(motion);
    }

    /// What a click or Enter on a link does.
    fn follow(&self, target: &str) {
        match link_target(target) {
            LinkTarget::External(address) => {
                let state = Rc::downgrade(&self.state);
                open_address(&address, move |error| {
                    if let Some(state) = state.upgrade() {
                        // Translators: {error} is the reason the link could not be opened.
                        (state.say)(
                            &gettext("Cannot open the link: {error}").fill(&[("error", &error)]),
                        );
                    }
                });
            }
            LinkTarget::Anchor(name) => {
                let block = self.state.document.borrow().anchors.get(&name).copied();
                match block {
                    Some(block) => self.jump(block),
                    None => (self.state.say)(target),
                }
            }
            LinkTarget::Nothing => (self.state.say)(target),
        }
    }

    fn picture(&self, target: &str, alt: &str, link: Option<&str>) -> gtk::Widget {
        let holder = gtk::Box::new(gtk::Orientation::Vertical, 4);
        holder.set_widget_name("document-picture");
        let known = self.state.pictures.borrow().known.get(target).cloned();
        match (&self.state.folder, known) {
            (_, Some(texture)) => fill(&holder, texture.as_ref(), alt),
            (None, None) => fill(&holder, None, alt),
            (Some(folder), None) => {
                holder.append(&note(alt));
                let mut pictures = self.state.pictures.borrow_mut();
                pictures
                    .waiting
                    .entry(target.to_owned())
                    .or_default()
                    .push((holder.downgrade(), alt.to_owned()));
                if pictures.loading.insert(target.to_owned()) {
                    drop(pictures);
                    self.load(folder.clone(), target.to_owned());
                }
            }
        }
        if let Some(address) = link {
            // A picture that is a link: the address is written under it.
            let label = gtk::Label::new(None);
            wrapping(&label);
            let escaped = glib::markup_escape_text(address);
            label.set_markup(&format!("<a href=\"{escaped}\">{escaped}</a>"));
            label.add_css_class("caption");
            self.connect_links(&label);
            holder.append(&label);
        }
        holder.upcast()
    }

    fn load(&self, folder: PathBuf, target: String) {
        let cancel = self.state.cancel.borrow().clone();
        let wanted = target.clone();
        let token = cancel.clone();
        let work = gio::spawn_blocking(move || load_picture(&folder, &wanted, &token));
        let state = Rc::downgrade(&self.state);
        glib::spawn_future_local(async move {
            let texture = work.await.ok().flatten();
            let Some(state) = state.upgrade() else { return };
            if cancel.is_cancelled() {
                return;
            }
            let mut pictures = state.pictures.borrow_mut();
            pictures.loading.remove(&target);
            let pixels = |texture: &Option<gtk::gdk::Texture>| {
                texture.as_ref().map_or(0, |texture| {
                    i64::from(texture.width()) * i64::from(texture.height())
                })
            };
            pictures.pixels += pixels(&texture);
            pictures.known.insert(target.clone(), texture.clone());
            pictures.order.push_back(target.clone());
            while pictures.pixels > CACHED_PIXELS && pictures.order.len() > 1 {
                if let Some(oldest) = pictures.order.pop_front()
                    && let Some(old) = pictures.known.remove(&oldest)
                {
                    pictures.pixels -= pixels(&old);
                }
            }
            for (holder, alt) in pictures.waiting.remove(&target).unwrap_or_default() {
                if let Some(holder) = holder.upgrade() {
                    // The address under a linked picture stays.
                    if let Some(placeholder) = holder.first_child() {
                        holder.remove(&placeholder);
                    }
                    let link = holder.first_child();
                    fill(&holder, texture.as_ref(), &alt);
                    if let Some(link) = link {
                        holder.reorder_child_after(&link, holder.last_child().as_ref());
                    }
                }
            }
        });
    }
}

/// The block a row widget shows.
fn block_index(row: &impl IsA<gtk::Widget>) -> Option<usize> {
    row.widget_name()
        .strip_prefix("document-block-")?
        .parse()
        .ok()
}

/// Reads and decodes a picture of the document, on a worker thread; none when
/// it must not or cannot be shown.
fn load_picture(
    folder: &std::path::Path,
    target: &str,
    cancel: &CancelToken,
) -> Option<gtk::gdk::Texture> {
    let _one = crate::viewer::viewer_widget::DECODING
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if cancel.is_cancelled() {
        return None;
    }
    let (path, bytes) = read_picture(folder, target, MAX_PICTURE_BYTES, cancel).ok()??;
    pictures::load_bounded(bytes, path.file_name()?, PICTURE_EDGE, cancel).ok()
}

/// Puts the picture, or what stands for one that is not shown, into `holder`.
fn fill(holder: &gtk::Box, texture: Option<&gtk::gdk::Texture>, alt: &str) {
    let Some(texture) = texture else {
        // Translators: shown in a rendered document in place of a picture that
        // is not loaded; {text} is the text the document gives for it.
        let text = gettext("[{text} (picture not loaded)]").fill(&[("text", &alt)]);
        holder.prepend(&note(&text));
        return;
    };
    let picture = gtk::Picture::for_paintable(texture);
    picture.set_can_shrink(true);
    picture.set_content_fit(gtk::ContentFit::ScaleDown);
    picture.set_halign(gtk::Align::Start);
    picture.set_alternative_text(Some(alt));
    picture.set_tooltip_text(Some(alt));
    holder.prepend(&picture);
}

fn note(text: &str) -> gtk::Label {
    let label = plain_label(text);
    label.add_css_class("dim-label");
    label
}

fn wrapping(label: &gtk::Label) {
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_natural_wrap_mode(gtk::NaturalWrapMode::None);
    label.set_xalign(0.0);
    label.set_selectable(true);
    // GTK selects all of a label that gets the focus, and then finds no link
    // in it: the cursor goes to the start, from where Tab steps through the
    // links.
    label.connect_has_focus_notify(|label| {
        if !label.has_focus() {
            return;
        }
        let label = label.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(label) = label.upgrade()
                && label.has_focus()
                && label.selection_bounds().is_some_and(|(start, end)| {
                    start == 0 && usize::try_from(end).ok() == Some(label.text().chars().count())
                })
            {
                label.select_region(0, 0);
            }
        });
    });
}

fn plain_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(&text.replace('\0', "\u{fffd}")));
    wrapping(&label);
    label
}

/// Code in the font of the viewer, on a background of its own. The pieces of
/// one block (`joined` to the one before, `goes_on` in the next) make one box.
fn code_box(label: &gtk::Label, joined: bool, goes_on: bool) -> gtk::Widget {
    label.add_css_class("document-code-text");
    let holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
    holder.add_css_class("document-code");
    if joined {
        holder.add_css_class("joined-before");
    }
    if goes_on {
        holder.add_css_class("joined-after");
    }
    holder.add_css_class(VIEWER_CLASS);
    holder.append(label);
    holder.upcast()
}

/// `code` with a button that copies `text`, shown on hover and focus.
fn with_copy_button(code: &gtk::Widget, text: &str) -> gtk::Widget {
    let button = gtk::Button::from_icon_name("edit-copy-symbolic");
    button.set_widget_name("document-copy");
    button.add_css_class("document-copy");
    button.set_halign(gtk::Align::End);
    button.set_valign(gtk::Align::Start);
    button.set_focus_on_click(false);
    let name = gettext("Copy");
    button.set_tooltip_text(Some(&name));
    button.update_property(&[gtk::accessible::Property::Label(&name)]);
    let text = text.replace('\0', "\u{fffd}");
    button.connect_clicked(move |button| button.clipboard().set_text(&text));
    let overlay = gtk::Overlay::new();
    overlay.add_css_class("document-code-block");
    overlay.set_child(Some(code));
    overlay.add_overlay(&button);
    overlay.upcast()
}

/// The copy button of the row widget `holder`.
fn copy_button_in(holder: &gtk::Widget) -> Option<gtk::Widget> {
    std::iter::successors(holder.first_child()?.first_child(), WidgetExt::next_sibling)
        .find(|child| child.has_css_class("document-code-block"))
        .and_then(|overlay| overlay.last_child())
}

/// The bullet, number or box before an item, or the space it takes.
fn marker(block: &Block) -> gtk::Widget {
    let text = match block.marker {
        Some(Marker::Bullet) => "•".to_owned(),
        Some(Marker::Number(number)) => format!("{number}."),
        Some(Marker::Task(true)) => "☑".to_owned(),
        Some(Marker::Task(false)) => "☐".to_owned(),
        Some(Marker::Footnote(number)) => format!("[{number}]"),
        None => String::new(),
    };
    let label = gtk::Label::new(Some(&text));
    label.set_xalign(1.0);
    label.set_yalign(0.0);
    label.set_valign(gtk::Align::Start);
    label.set_margin_end(6);
    label.set_size_request(INDENT * i32::from(block.indent) - 6, -1);
    match block.marker {
        Some(Marker::Task(done)) => {
            let name = if done {
                gettext("Task done")
            } else {
                gettext("Task not done")
            };
            label.update_property(&[gtk::accessible::Property::Label(&name)]);
        }
        None => label.set_accessible_role(gtk::AccessibleRole::Presentation),
        _ => {}
    }
    label.upcast()
}

/// What is said at the end of a document that is not shown in full.
pub(crate) fn cut_notes(cuts: &[Cut]) -> Vec<String> {
    cuts.iter()
        .map(|cut| match cut {
            Cut::Size => gettext(
                "The file is too large to preview in full: only its start is shown. The text view has all of it.",
            ),
            Cut::Length => gettext(
                "The document is too long to preview in full: the rest is left out.",
            ),
            Cut::Nesting => gettext(
                "Quotes or lists are nested too deeply: the preview ends before that place.",
            ),
            Cut::Table => gettext("Some columns or rows of tables are left out."),
        })
        .collect()
}

fn notice(cuts: &[Cut]) -> gtk::Label {
    let label = plain_label(&cut_notes(cuts).join("\n"));
    label.add_css_class("warning");
    label.set_hexpand(true);
    label
}
