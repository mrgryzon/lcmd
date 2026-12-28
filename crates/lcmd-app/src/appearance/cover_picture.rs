//! A skin's pictures behind the main window and behind the file lists, when
//! placed as `cover`: drawn from a texture of exactly the size they cover on
//! the screen. As a CSS background a picture would be resampled in every
//! frame, which costs much without OpenGL or Vulkan. The veil is part of the
//! texture's alpha; the color under it is the style sheet's.
//!
//! The texture is made on a worker thread. Until it is there, and while the
//! size keeps changing, the whole picture is drawn scaled by the renderer, as
//! a CSS background would be.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, graphene};
use lcmd_core::appearance::skin::{cover::scale_to_cover, css::FILE_LIST_CLASS};
use libadwaita as adw;

use super::skin_pictures::Prepared;

/// How long the size has to stay before the picture is scaled to it.
const SETTLE: Duration = Duration::from_millis(150);

/// Where a picture lies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Slot {
    Window,
    FileList,
}

/// The picture to draw and the veil over it.
#[derive(Clone)]
pub(super) struct Cover {
    pub picture: Rc<Prepared>,
    /// 0 to 1.
    pub veil: f64,
}

impl Cover {
    /// What is left of the picture through the veil, as the style sheet would
    /// write it (two decimals).
    fn opacity(&self) -> f64 {
        1.0 - (self.veil * 100.0).round() / 100.0
    }
}

struct Source {
    cover: Cover,
    /// Tells one picture from the next.
    generation: u64,
    /// The whole picture with the veil, while a widget draws it.
    whole: glib::WeakRef<gdk::Texture>,
}

impl Source {
    fn size(&self) -> (usize, usize) {
        (self.cover.picture.width, self.cover.picture.height)
    }

    /// Makes the pixels of a size, on whatever thread it is called.
    fn scaler(&self) -> impl FnOnce((usize, usize)) -> Vec<u8> + Send + 'static {
        let picture = &self.cover.picture;
        let pixels = picture.rgba.clone();
        let layout = (picture.width, picture.height, picture.stride);
        let opacity = self.cover.opacity();
        move |size| scale_to_cover(&pixels, layout, size, opacity)
    }

    fn whole(&self) -> gdk::Texture {
        self.whole.upgrade().unwrap_or_else(|| {
            let size = self.size();
            let made = texture(self.scaler()(size), size);
            self.whole.set(Some(&made));
            made
        })
    }
}

fn texture(pixels: Vec<u8>, (width, height): (usize, usize)) -> gdk::Texture {
    let side = |value: usize| i32::try_from(value).unwrap_or(i32::MAX);
    gdk::MemoryTexture::new(
        side(width),
        side(height),
        gdk::MemoryFormat::B8g8r8a8Premultiplied,
        &glib::Bytes::from_owned(pixels),
        width * 4,
    )
    .upcast()
}

thread_local! {
    static SOURCES: RefCell<[Option<Rc<Source>>; 2]> = const { RefCell::new([None, None]) };
    static DRAWING: RefCell<Vec<Registered>> = const { RefCell::new(Vec::new()) };
    static GENERATION: Cell<u64> = const { Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// How often a picture was scaled to a size, by slot.
    static SCALED: Cell<[usize; 2]> = const { Cell::new([0, 0]) };
}

/// How often the picture of `slot` was scaled to a size.
#[cfg(test)]
pub(crate) fn scaled_count(slot: Slot) -> usize {
    SCALED.get()[slot as usize]
}

fn current(slot: Slot) -> Option<Rc<Source>> {
    SOURCES.with(|sources| sources.borrow()[slot as usize].clone())
}

/// A widget that has drawn a picture.
struct Registered {
    slot: Slot,
    widget: glib::WeakRef<gtk::Widget>,
    state: Weak<RefCell<State>>,
}

/// Makes `cover` the picture of `slot`; `None` for none, which frees what was
/// made of the earlier one.
pub(super) fn set(slot: Slot, cover: Option<Cover>) {
    let unchanged = match (&current(slot), &cover) {
        (Some(old), Some(new)) => {
            Rc::ptr_eq(&old.cover.picture, &new.picture)
                && (old.cover.opacity() - new.opacity()).abs() < f64::EPSILON
        }
        (None, None) => true,
        _ => false,
    };
    if unchanged {
        return;
    }
    let generation = GENERATION.get() + 1;
    GENERATION.set(generation);
    SOURCES.with(|sources| {
        sources.borrow_mut()[slot as usize] = cover.map(|cover| {
            Rc::new(Source {
                cover,
                generation,
                whole: glib::WeakRef::new(),
            })
        });
    });
    for (widget, state) in drawing(slot) {
        forget(&state);
        widget.queue_draw();
    }
}

/// The widgets that draw the picture of `slot`.
fn drawing(slot: Slot) -> Vec<(gtk::Widget, Rc<RefCell<State>>)> {
    DRAWING.with(|drawing| {
        drawing
            .borrow()
            .iter()
            .filter(|known| known.slot == slot)
            .filter_map(|known| Some((known.widget.upgrade()?, known.state.upgrade()?)))
            .collect()
    })
}

/// A picture and a size in device pixels.
type Key = (u64, (usize, usize));

#[derive(Default)]
struct State {
    /// The texture of exactly a size.
    scaled: Option<(Key, gdk::Texture)>,
    /// The whole picture, drawn while `scaled` does not fit.
    whole: Option<gdk::Texture>,
    /// What was last asked for.
    wanted: Option<Key>,
    timer: Option<glib::SourceId>,
}

/// Drops everything made of a picture.
fn forget(state: &RefCell<State>) {
    let old = std::mem::take(&mut *state.borrow_mut());
    if let Some(timer) = old.timer {
        timer.remove();
    }
}

/// What one widget keeps of the picture it draws.
#[derive(Default)]
pub(crate) struct Drawn {
    state: Rc<RefCell<State>>,
    registered: Cell<bool>,
}

impl Drop for Drawn {
    fn drop(&mut self) {
        forget(&self.state);
    }
}

impl Drawn {
    /// Draws the picture of `slot`, if there is one, over the whole of
    /// `widget`; to be called first in its `snapshot`.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    pub(crate) fn draw(
        &self,
        widget: &impl IsA<gtk::Widget>,
        slot: Slot,
        snapshot: &gtk::Snapshot,
    ) {
        let widget = widget.upcast_ref::<gtk::Widget>();
        if !self.registered.replace(true) {
            DRAWING.with(|drawing| {
                let mut drawing = drawing.borrow_mut();
                drawing.retain(|known| known.widget.upgrade().is_some());
                drawing.push(Registered {
                    slot,
                    widget: widget.downgrade(),
                    state: Rc::downgrade(&self.state),
                });
            });
        }
        let Some(source) = current(slot) else { return };
        let (width, height) = (f64::from(widget.width()), f64::from(widget.height()));
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        // The surface knows fractional scales.
        let scale = widget
            .native()
            .and_then(|native| native.surface())
            .map_or_else(
                || f64::from(widget.scale_factor()),
                |surface| surface.scale(),
            );
        // A thousandth, so that rounding errors add no pixel.
        let device = |side: f64| (side * scale - 0.001).ceil() as usize;
        let key = (source.generation, (device(width), device(height)));
        want(&self.state, widget, slot, key);
        let rect = |x: f64, y: f64, width: f64, height: f64| {
            graphene::Rect::new(x as f32, y as f32, width as f32, height as f32)
        };
        let mut state = self.state.borrow_mut();
        // A texture of another size is of no use any more.
        if state.scaled.as_ref().is_some_and(|(made, _)| *made != key) {
            state.scaled = None;
        }
        let (texture, place) = match &state.scaled {
            Some((made, texture)) if *made == key => {
                let (columns, rows) = key.1;
                (
                    texture.clone(),
                    rect(0.0, 0.0, columns as f64 / scale, rows as f64 / scale),
                )
            }
            _ => {
                let whole = state.whole.get_or_insert_with(|| source.whole()).clone();
                let (columns, rows) = source.size();
                let cover = (width / columns as f64).max(height / rows as f64);
                let (drawn_width, drawn_height) = (columns as f64 * cover, rows as f64 * cover);
                (
                    whole,
                    rect(
                        (width - drawn_width) / 2.0,
                        (height - drawn_height) / 2.0,
                        drawn_width,
                        drawn_height,
                    ),
                )
            }
        };
        snapshot.push_clip(&rect(0.0, 0.0, width, height));
        snapshot.append_texture(&texture, &place);
        snapshot.pop();
    }
}

/// Has the picture scaled for `key`, unless that was asked for already: at once for a new picture, else when the size has stayed.
fn want(state: &Rc<RefCell<State>>, widget: &gtk::Widget, slot: Slot, key: Key) {
    let mut now = state.borrow_mut();
    if now.wanted == Some(key) {
        return;
    }
    let new_picture = now.wanted.is_none_or(|(picture, _)| picture != key.0);
    now.wanted = Some(key);
    if let Some(timer) = now.timer.take() {
        timer.remove();
    }
    let delay = if new_picture { Duration::ZERO } else { SETTLE };
    let (weak, widget) = (Rc::downgrade(state), widget.downgrade());
    now.timer = Some(glib::timeout_add_local_once(delay, move || {
        if let Some(state) = weak.upgrade() {
            scale(&state, widget, slot, key);
        }
    }));
}

fn scale(state: &Rc<RefCell<State>>, widget: glib::WeakRef<gtk::Widget>, slot: Slot, key: Key) {
    state.borrow_mut().timer = None;
    let Some(source) = current(slot).filter(|source| source.generation == key.0) else {
        return;
    };
    #[cfg(test)]
    {
        let mut counts = SCALED.get();
        counts[slot as usize] += 1;
        SCALED.set(counts);
    }
    let scaler = source.scaler();
    let weak = Rc::downgrade(state);
    glib::spawn_future_local(async move {
        let Ok(pixels) = gio::spawn_blocking(move || scaler(key.1)).await else {
            return;
        };
        let (Some(state), Some(widget)) = (weak.upgrade(), widget.upgrade()) else {
            return;
        };
        let mut now = state.borrow_mut();
        // Another size or picture was asked for meanwhile.
        if now.wanted != Some(key) || pixels.is_empty() {
            return;
        }
        now.scaled = Some((key, texture(pixels, key.1)));
        now.whole = None;
        drop(now);
        widget.queue_draw();
    });
}

/// The size in device pixels of the texture `widget` draws 1:1, if it has one
/// for the size it was last drawn at.
#[cfg(test)]
pub(crate) fn scaled_size(widget: &gtk::Widget, slot: Slot) -> Option<(usize, usize)> {
    let (_, state) = drawing(slot)
        .into_iter()
        .find(|(known, _)| known == widget)?;
    let state = state.borrow();
    state
        .scaled
        .as_ref()
        .filter(|(key, _)| Some(*key) == state.wanted)
        .map(|((_, size), _)| *size)
}

#[cfg(test)]
pub(crate) fn holds_textures(slot: Slot) -> bool {
    drawing(slot).iter().any(|(_, state)| {
        let state = state.borrow();
        state.scaled.is_some() || state.whole.is_some()
    })
}

mod imp {
    use super::{Drawn, FILE_LIST_CLASS, Slot, adw};
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;
    use libadwaita::subclass::prelude::*;

    #[derive(Default)]
    pub struct CoverArea {
        picture: Drawn,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CoverArea {
        const NAME: &'static str = "LcmdCoverArea";
        type Type = super::CoverArea;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for CoverArea {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().add_css_class(FILE_LIST_CLASS);
        }
    }

    impl WidgetImpl for CoverArea {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.picture.draw(&*self.obj(), Slot::FileList, snapshot);
            self.parent_snapshot(snapshot);
        }
    }

    impl BinImpl for CoverArea {}
}

glib::wrapper! {
    /// The widget behind the file lists of a panel.
    pub struct CoverArea(ObjectSubclass<imp::CoverArea>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}
