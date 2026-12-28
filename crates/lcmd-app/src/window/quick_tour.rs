//! The quick tour: five short steps on a card in the main window, next to the
//! part of the window each step speaks of. It comes by itself at the first
//! start of a new user (`application.rs` asks for it) and on the command
//! "Quick tour".
//!
//! The card is a child of the window's overlay, not a popover: it stays inside
//! the window, places itself the same way on Wayland, X11 and Windows (also in
//! a narrow window) and needs no surface of its own to take the focus. A clear
//! layer under it ([`Shield`]) keeps the pointer away from the window while it
//! is shown, except from the title bar's window buttons and empty parts, and
//! [`LcmdWindow::dialog_is_open`] keeps the window's keys away, as for a
//! dialog. Nothing is animated.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_app::command_surfaces::{effective_accels, primary_accel};
use libadwaita as adw;
use libadwaita::prelude::{AdwApplicationWindowExt, BinExt};

use crate::i18n::{Fill, gettext};
use crate::launch::open::Initial;
use crate::window::LcmdWindow;

/// The state key that says the tour has been shown.
const SHOWN_KEY: &str = "general.tour_shown";
/// The number of steps.
pub(crate) const STEPS: usize = 5;
/// The card is never wider than this, nor closer than [`MARGIN`] to the edges.
const CARD_WIDTH: i32 = 380;
const MARGIN: i32 = 8;

/// What the texts of the steps depend on.
#[derive(Clone, Debug, Default)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct Facts {
    /// Shortcut labels as configured; `None` for a command without a key.
    pub copy: Option<String>,
    pub move_to: Option<String>,
    pub places: Option<String>,
    pub palette: Option<String>,
    pub help: Option<String>,
    pub shortcuts: Option<String>,
    /// The key that brings back the second panel, when only one is shown.
    pub both_panels: Option<String>,
    pub one_panel: bool,
    pub quick_view: bool,
    pub button_bar: bool,
    /// Places lists servers.
    pub servers: bool,
}

/// The title and the text of `step` (from 0).
pub(crate) fn step_texts(step: usize, facts: &Facts) -> (String, String) {
    match step {
        0 => (gettext("Two panels"), panels_text(facts)),
        1 => (gettext("Copy and move"), copy_text(facts)),
        2 => (gettext("Places"), places_text(facts)),
        3 => (gettext("Menu and command palette"), palette_text(facts)),
        _ => (gettext("Help"), help_text(facts)),
    }
}

fn panels_text(facts: &Facts) -> String {
    if facts.quick_view {
        return gettext(
            "lcmd works with two panels, and Quick view takes the place of one now. Close it to see both.",
        );
    }
    if facts.one_panel {
        return match &facts.both_panels {
            // Translators: {key} is a shortcut such as "Alt+Shift+F1".
            Some(key) => {
                gettext("lcmd works with two panels, and only one is shown now. {key} shows both.")
                    .fill(&[("key", key)])
            }
            None => gettext(
                "lcmd works with two panels, and only one is shown now. The Show menu brings back the other.",
            ),
        };
    }
    // Translators: {key} is the key that changes the panel, "Tab".
    gettext("One panel is active: the one with the cursor. {key} changes to the other one.")
        .fill(&[("key", &"Tab")])
}

fn copy_text(facts: &Facts) -> String {
    let text = match (&facts.copy, &facts.move_to) {
        // Translators: {copy} and {move} are shortcuts such as "F5" and "F6".
        (Some(copy), Some(to)) => gettext(
            "{copy} copies and {move} moves what is marked, or else the item under the cursor, to the other panel.",
        )
        .fill(&[("copy", copy), ("move", to)]),
        // Translators: {copy} is a shortcut such as "F5". "Move" is the command in the Files menu.
        (Some(copy), None) => gettext(
            "{copy} copies what is marked, or else the item under the cursor, to the other panel. “Move” is in the Files menu.",
        )
        .fill(&[("copy", copy)]),
        // Translators: {move} is a shortcut such as "F6". "Copy" is the command in the Files menu.
        (None, Some(to)) => gettext(
            "{move} moves what is marked, or else the item under the cursor, to the other panel. “Copy” is in the Files menu.",
        )
        .fill(&[("move", to)]),
        (None, None) => gettext(
            "“Copy” and “Move” in the Files menu take what is marked, or else the item under the cursor, to the other panel.",
        ),
    };
    // With one key missing, the text has its two sentences already.
    if facts.button_bar && facts.copy.is_some() == facts.move_to.is_some() {
        join(
            text,
            &gettext("The bar at the bottom has buttons for the usual actions."),
        )
    } else {
        text
    }
}

fn places_text(facts: &Facts) -> String {
    let what = if facts.servers {
        gettext("Your folders, drives, bookmarks and servers are in Places.")
    } else {
        gettext("Your folders, drives and bookmarks are in Places.")
    };
    let how = match &facts.places {
        // Translators: "it" is Places. {key} is a shortcut such as "Ctrl+D".
        Some(key) => {
            gettext("The folder button above a panel, or {key}, opens it.").fill(&[("key", key)])
        }
        // Translators: "it" is Places.
        None => gettext("The folder button above a panel opens it."),
    };
    join(what, &how)
}

fn palette_text(facts: &Facts) -> String {
    let how = match &facts.palette {
        // Translators: {key} is a shortcut such as "Ctrl+Shift+P".
        Some(key) => gettext("{key} opens the command palette, which finds every command by name.")
            .fill(&[("key", key)]),
        None => gettext("The command palette, in the Commands menu, finds every command by name."),
    };
    join(gettext("The main menu has the commands."), &how)
}

fn help_text(facts: &Facts) -> String {
    let guide = match (&facts.help, &facts.shortcuts) {
        // Translators: {help} and {shortcuts} are shortcuts such as "F1" and "Ctrl+?".
        (Some(help), Some(shortcuts)) => {
            gettext("{help} opens the guide and {shortcuts} lists all shortcuts.")
                .fill(&[("help", help), ("shortcuts", shortcuts)])
        }
        // Translators: {help} is a shortcut such as "F1".
        (Some(help), None) => {
            gettext("{help} opens the guide, and the Help menu lists all shortcuts.")
                .fill(&[("help", help)])
        }
        // Translators: {shortcuts} is a shortcut such as "Ctrl+?".
        (None, Some(shortcuts)) => {
            gettext("{shortcuts} lists all shortcuts, and the guide is in the Help menu.")
                .fill(&[("shortcuts", shortcuts)])
        }
        (None, None) => gettext("The guide and all shortcuts are in the Help menu."),
    };
    join(
        guide,
        // Translators: "Undo" is the command of that name.
        &gettext("“Undo” takes back most mistakes, and the Help menu starts this tour again."),
    )
}

/// Two whole sentences, one after the other.
fn join(first: String, second: &str) -> String {
    first + " " + second
}

/// The label of the configured shortcut of the command `id`, if it has one.
fn key_label(window: &LcmdWindow, id: &str) -> Option<String> {
    let bindings = window.config_snapshot().keymap.bindings;
    primary_accel(id, &effective_accels(&bindings))
        .and_then(gtk::accelerator_parse)
        .map(|(key, modifiers)| gtk::accelerator_get_label(key, modifiers).to_string())
}

fn facts(window: &LcmdWindow) -> Facts {
    let shown = window.layout().shown_side();
    Facts {
        copy: key_label(window, "file.copy"),
        move_to: key_label(window, "file.move"),
        places: key_label(window, "nav.places-active"),
        palette: key_label(window, "app.command-palette"),
        help: key_label(window, "help.contents"),
        shortcuts: key_label(window, "help.shortcuts"),
        both_panels: shown.and_then(|side| {
            let id = match side {
                lcmd_core::Side::Left => "show.only-left",
                lcmd_core::Side::Right => "show.only-right",
            };
            key_label(window, id)
        }),
        one_panel: shown.is_some(),
        quick_view: crate::viewer::viewer_integration::quick_view_side(window).is_some(),
        button_bar: button_bar(window).is_some(),
        servers: crate::network::places_available(),
    }
}

pub(crate) fn button_bar(window: &LcmdWindow) -> Option<gtk::Widget> {
    let slot = window.imp().button_slot.get();
    (slot.is_mapped() && slot.child().is_some_and(|bar| bar.is_visible())).then(|| slot.upcast())
}

/// What `step` points at, or the next best place; `None` when there is none.
fn target(window: &LcmdWindow, step: usize) -> Option<gtk::Widget> {
    let active = window.active();
    let panel = |side| window.panel(side).clone().upcast::<gtk::Widget>();
    let widget = match step {
        0 => Some(panel(active.other()))
            .filter(gtk::prelude::WidgetExt::is_mapped)
            .unwrap_or_else(|| panel(active)),
        1 => button_bar(window).unwrap_or_else(|| panel(active)),
        2 => Some(window.places_button_for(active).upcast::<gtk::Widget>())
            .filter(gtk::prelude::WidgetExt::is_mapped)
            .unwrap_or_else(|| panel(active)),
        _ => window.main_menu_button().clone().upcast(),
    };
    widget.is_mapped().then_some(widget)
}

/// Where a card of `width` by `height` goes in an area of `area` for `target`:
/// below or above it, else inside it when it is large, else beside it, else
/// where it covers least of it.
pub(crate) fn place(
    area: (i32, i32),
    target: Option<gtk::gdk::Rectangle>,
    width: i32,
    height: i32,
) -> gtk::gdk::Rectangle {
    let (area_width, area_height) = area;
    let inside_x = |x: i32| {
        x.min(area_width - width - MARGIN)
            .max(MARGIN.min(area_width - width))
    };
    let inside_y = |y: i32| {
        y.min(area_height - height - MARGIN)
            .max(MARGIN.min(area_height - height))
    };
    // Also for a target that is partly outside.
    let at = |x, y| gtk::gdk::Rectangle::new(inside_x(x), inside_y(y), width, height);
    let Some(target) = target else {
        return at((area_width - width) / 2, (area_height - height) / 2);
    };
    let (left, top) = (target.x(), target.y());
    let (right, bottom) = (left + target.width(), top + target.height());
    let centred_x = left + (target.width() - width) / 2;
    let centred_y = top + (target.height() - height) / 2;
    if target.width() >= width + 2 * MARGIN && target.height() >= height + 2 * MARGIN {
        at(centred_x, centred_y)
    } else if bottom + MARGIN + height + MARGIN <= area_height {
        at(centred_x, bottom + MARGIN)
    } else if top - MARGIN - height >= MARGIN {
        at(centred_x, top - MARGIN - height)
    } else if right + MARGIN + width + MARGIN <= area_width {
        at(right + MARGIN, centred_y)
    } else if left - MARGIN - width >= MARGIN {
        at(left - MARGIN - width, centred_y)
    } else if top > area_height - bottom {
        at(centred_x, top - MARGIN - height)
    } else {
        at(centred_x, bottom + MARGIN)
    }
}

/// Whether the pointer may reach `hit` of the title bar: the window's own
/// buttons and the empty parts, by which the window is moved; nothing of
/// lcmd's own that can be pressed.
fn is_window_part(hit: gtk::Widget, header: &adw::HeaderBar) -> bool {
    let mut pressable = false;
    let mut widget = Some(hit);
    while let Some(current) = widget.filter(|current| current != header) {
        // The window's buttons are buttons inside these.
        if current.is::<gtk::WindowControls>() {
            return true;
        }
        pressable |= current.is::<gtk::Button>()
            || current.is::<gtk::MenuButton>()
            || current.is::<gtk::ScrolledWindow>();
        widget = current.parent();
    }
    !pressable
}

mod imp {
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;
    use libadwaita as adw;

    #[derive(Default)]
    pub struct Shield {
        pub(super) header: glib::WeakRef<adw::HeaderBar>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Shield {
        const NAME: &'static str = "LcmdTourShield";
        type Type = super::Shield;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Shield {}

    impl WidgetImpl for Shield {
        /// Not there for the pointer where the title bar is the window's.
        fn contains(&self, x: f64, y: f64) -> bool {
            if !self.parent_contains(x, y) {
                return false;
            }
            let Some(header) = self.header.upgrade() else {
                return true;
            };
            #[allow(clippy::cast_possible_truncation)]
            let point = gtk::graphene::Point::new(x as f32, y as f32);
            self.obj()
                .compute_point(&header, &point)
                .and_then(|point| {
                    header.pick(
                        f64::from(point.x()),
                        f64::from(point.y()),
                        gtk::PickFlags::DEFAULT,
                    )
                })
                .is_none_or(|hit| !super::is_window_part(hit, &header))
        }
    }
}

glib::wrapper! {
    /// The clear layer between the card and the window.
    pub struct Shield(ObjectSubclass<imp::Shield>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Shield {
    fn new(header: &adw::HeaderBar) -> Self {
        let shield: Self = glib::Object::new();
        shield.imp().header.set(Some(header));
        shield.set_widget_name("quick-tour-scrim");
        shield
    }
}

/// The tour a window shows.
pub(crate) struct Tour {
    /// Keeps the pointer from the window.
    scrim: Shield,
    /// The frame around what the step points at.
    ring: gtk::Box,
    card: gtk::Box,
    counter: gtk::Label,
    title: gtk::Label,
    text: gtk::Label,
    skip: gtk::Button,
    back: gtk::Button,
    next: gtk::Button,
    step: Cell<usize>,
    target: RefCell<Option<glib::WeakRef<gtk::Widget>>>,
    previous_focus: Option<glib::WeakRef<gtk::Widget>>,
    /// What is disconnected again. Weak: the window holds the tour.
    handlers: RefCell<Vec<(glib::WeakRef<glib::Object>, glib::SignalHandlerId)>>,
}

impl Tour {
    fn new(window: &LcmdWindow) -> Rc<Self> {
        let scrim = Shield::new(window.header_bar());
        let ring = gtk::Box::new(gtk::Orientation::Vertical, 0);
        ring.set_widget_name("quick-tour-ring");
        ring.add_css_class("quick-tour-ring");
        ring.set_can_target(false);
        crate::a11y::hide(&ring);

        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .accessible_role(gtk::AccessibleRole::Dialog)
            .name("quick-tour")
            .css_classes(["quick-tour"])
            .build();
        card.update_property(&[gtk::accessible::Property::Modal(true)]);
        let label = |classes: &[&str]| {
            gtk::Label::builder()
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .css_classes(classes)
                .build()
        };
        let counter = label(&["caption", "dim-label", "numeric"]);
        let title = label(&["heading"]);
        let text = label(&[]);
        text.set_vexpand(true);
        let skip = gtk::Button::with_label(&gettext("Skip"));
        let back = gtk::Button::with_label(&gettext("Back"));
        back.set_hexpand(true);
        back.set_halign(gtk::Align::End);
        let next = gtk::Button::with_label(&gettext("Next"));
        next.add_css_class("suggested-action");
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        buttons.set_margin_top(6);
        buttons.append(&skip);
        // Holds the place of "Back", so that "Next" does not move.
        let middle = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        middle.set_hexpand(true);
        middle.set_halign(gtk::Align::Fill);
        middle.append(&back);
        buttons.append(&middle);
        buttons.append(&next);
        for widget in [
            counter.upcast_ref::<gtk::Widget>(),
            title.upcast_ref(),
            text.upcast_ref(),
            buttons.upcast_ref(),
        ] {
            card.append(widget);
        }

        Rc::new(Self {
            scrim,
            ring,
            card,
            counter,
            title,
            text,
            skip,
            back,
            next,
            step: Cell::new(0),
            target: RefCell::default(),
            previous_focus: gtk::prelude::GtkWindowExt::focus(window)
                .map(|widget| widget.downgrade()),
            handlers: RefCell::default(),
        })
    }

    fn connect(self: &Rc<Self>, window: &LcmdWindow) {
        let weak = window.downgrade();
        let with_tour = move |action: fn(&LcmdWindow, &Tour)| {
            let weak = weak.clone();
            move || {
                if let Some(window) = weak.upgrade()
                    && let Some(tour) = current(&window)
                {
                    action(&window, &tour);
                }
            }
        };
        let skip = with_tour(|window, _| close(window));
        self.skip.connect_clicked(move |_| skip());
        let back = with_tour(|window, tour| {
            tour.show_step(window, tour.step.get().saturating_sub(1));
        });
        self.back.connect_clicked(move |_| back());
        let next = with_tour(|window, tour| {
            if tour.step.get() + 1 < STEPS {
                tour.show_step(window, tour.step.get() + 1);
            } else {
                close(window);
            }
        });
        self.next.connect_clicked(move |_| next());

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = window.downgrade();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            use gtk::gdk::Key;
            let Some((window, tour)) = weak
                .upgrade()
                .and_then(|window| current(&window).map(|tour| (window, tour)))
            else {
                return glib::Propagation::Proceed;
            };
            let backwards = modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK);
            // Right to left, the buttons stand the other way round.
            let mirrored = tour.card.direction() == gtk::TextDirection::Rtl;
            match key {
                Key::Escape => close(&window),
                // The focus stays on the card.
                Key::Tab | Key::KP_Tab => tour.move_focus(&window, backwards),
                Key::ISO_Left_Tab | Key::Up => tour.move_focus(&window, true),
                Key::Down => tour.move_focus(&window, false),
                Key::Left => tour.move_focus(&window, !mirrored),
                Key::Right => tour.move_focus(&window, mirrored),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        self.card.add_controller(keys);

        let overlay = window.palette_overlay();
        let weak = Rc::downgrade(self);
        let position = overlay.connect_get_child_position(move |overlay, child| {
            let tour = weak.upgrade()?;
            tour.position(overlay, child)
        });
        // Something that moves the focus behind the card (a panel that has
        // finished reading) gives it back; a dialog above the tour keeps it.
        let focus = window.connect_focus_widget_notify(|window| {
            let weak = window.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(window) = weak.upgrade() {
                    keep_focus(&window);
                }
            });
        });
        let mut handlers = self.handlers.borrow_mut();
        handlers.push((overlay.upcast_ref::<glib::Object>().downgrade(), position));
        handlers.push((window.upcast_ref::<glib::Object>().downgrade(), focus));
    }

    fn position(&self, overlay: &gtk::Overlay, child: &gtk::Widget) -> Option<gtk::gdk::Rectangle> {
        let area = (overlay.width(), overlay.height());
        let target = self
            .target
            .borrow()
            .as_ref()
            .and_then(glib::WeakRef::upgrade)
            .filter(gtk::prelude::WidgetExt::is_mapped)
            .and_then(|widget| widget.compute_bounds(overlay))
            .map(|bounds| {
                #[allow(clippy::cast_possible_truncation)]
                gtk::gdk::Rectangle::new(
                    bounds.x().round() as i32,
                    bounds.y().round() as i32,
                    bounds.width().round() as i32,
                    bounds.height().round() as i32,
                )
            });
        if child == self.ring.upcast_ref::<gtk::Widget>() {
            // Without a target the frame is outside the window.
            return Some(target.map_or_else(
                || gtk::gdk::Rectangle::new(-32, -32, 8, 8),
                |target| {
                    let x = (target.x() - 2).max(0);
                    let y = (target.y() - 2).max(0);
                    gtk::gdk::Rectangle::new(
                        x,
                        y,
                        (target.x() + target.width() + 2).min(area.0) - x,
                        (target.y() + target.height() + 2).min(area.1) - y,
                    )
                },
            ));
        }
        if child != self.card.upcast_ref::<gtk::Widget>() {
            return None;
        }
        let smallest = self.card.measure(gtk::Orientation::Horizontal, -1).0;
        let width = CARD_WIDTH.min(area.0 - 2 * MARGIN).max(smallest);
        let height = self.card.measure(gtk::Orientation::Vertical, width).0;
        Some(place(area, target, width, height))
    }

    fn show_step(&self, window: &LcmdWindow, step: usize) {
        self.step.set(step);
        let (title, text) = step_texts(step, &facts(window));
        // Translators: the step of the quick tour, as "1 of 5".
        self.counter
            .set_label(&gettext("{n} of {total}").fill(&[("n", &(step + 1)), ("total", &STEPS)]));
        self.title.set_label(&title);
        self.text.set_label(&text);
        self.back.set_visible(step > 0);
        // On the last step it would do what "Done" does.
        self.skip.set_visible(step + 1 < STEPS);
        self.next.set_label(&if step + 1 < STEPS {
            gettext("Next")
        } else {
            gettext("Done")
        });
        self.card
            .update_property(&[gtk::accessible::Property::Label(&title)]);
        // The announcement below carries the text: as the description of the
        // card too, a screen reader reads it a second time. Windows has no
        // announcements, so there the description is all it gets.
        if cfg!(windows) {
            self.card
                .update_property(&[gtk::accessible::Property::Description(&text)]);
        }
        self.target
            .replace(target(window, step).map(|widget| widget.downgrade()));
        window.palette_overlay().queue_allocate();
        gtk::prelude::GtkWindowExt::set_focus_visible(window, true);
        // A screen reader reads the card, with all its labels, as the focus
        // comes into it (the first step); afterwards the focus stays there.
        let entering = !gtk::prelude::GtkWindowExt::focus(window)
            .is_some_and(|focus| focus.is_ancestor(&self.card));
        self.next.grab_focus();
        if entering && !cfg!(windows) {
            return;
        }
        // Translators: said by a screen reader: {title} of a step of the quick
        // tour and its {text}; {counter} is such as "1 of 5".
        let said = gettext("{title}, {counter}. {text}").fill(&[
            ("title", &title),
            ("counter", &self.counter.label()),
            ("text", &text),
        ]);
        crate::a11y::announce(&self.card, &said);
    }

    fn move_focus(&self, window: &LcmdWindow, backwards: bool) {
        let buttons: Vec<&gtk::Button> = [&self.skip, &self.back, &self.next]
            .into_iter()
            .filter(|button| button.is_visible())
            .collect();
        let focus = gtk::prelude::GtkWindowExt::focus(window);
        let at = buttons
            .iter()
            .position(|button| focus.as_ref() == Some(button.upcast_ref()))
            .unwrap_or(buttons.len() - 1);
        let step = if backwards { buttons.len() - 1 } else { 1 };
        gtk::prelude::GtkWindowExt::set_focus_visible(window, true);
        buttons[(at + step) % buttons.len()].grab_focus();
    }

    #[cfg(test)]
    pub(crate) fn widgets(&self) -> (&gtk::Box, &gtk::Box) {
        (&self.card, &self.ring)
    }

    #[cfg(test)]
    pub(crate) fn labels(&self) -> (String, String, String) {
        (
            self.counter.label().into(),
            self.title.label().into(),
            self.text.label().into(),
        )
    }

    #[cfg(test)]
    pub(crate) fn buttons(&self) -> [&gtk::Button; 3] {
        [&self.skip, &self.back, &self.next]
    }

    #[cfg(test)]
    pub(crate) fn target(&self) -> Option<gtk::Widget> {
        self.target.borrow().as_ref()?.upgrade()
    }
}

/// The tour `window` shows, if any.
pub(crate) fn current(window: &LcmdWindow) -> Option<Rc<Tour>> {
    window.imp().tour.borrow().clone()
}

/// Shows the tour from its first step, whatever the window shows, and notes
/// that it has been shown.
pub(crate) fn start(window: &LcmdWindow) {
    if let Some(tour) = current(window) {
        tour.show_step(window, 0);
        return;
    }
    let tour = Tour::new(window);
    tour.connect(window);
    let overlay = window.palette_overlay();
    overlay.add_overlay(&tour.scrim);
    overlay.add_overlay(&tour.ring);
    overlay.add_overlay(&tour.card);
    window.imp().tour.replace(Some(tour.clone()));
    note_shown(window);
    tour.show_step(window, 0);
}

/// Written at once, so that a crash during the tour does not bring it back.
fn note_shown(window: &LcmdWindow) {
    let Some(store) = window.imp().config_store.get() else {
        return;
    };
    let mut store = store.borrow_mut();
    let Some(store) = store.as_mut() else {
        return;
    };
    if store.config().general.tour_shown {
        return;
    }
    if let Err(error) = store.set(SHOWN_KEY, true).and_then(|()| store.save()) {
        eprintln!("Configuration: {error}");
    }
}

/// Takes the tour away and puts the focus back in the active panel's list
/// (where it was before, when a tool covers the panels).
pub(crate) fn close(window: &LcmdWindow) {
    let Some(tour) = window.imp().tour.take() else {
        return;
    };
    for (object, handler) in tour.handlers.take() {
        if let Some(object) = object.upgrade() {
            object.disconnect(handler);
        }
    }
    let overlay = window.palette_overlay();
    for widget in [
        tour.scrim.upcast_ref::<gtk::Widget>(),
        tour.ring.upcast_ref(),
        tour.card.upcast_ref(),
    ] {
        overlay.remove_overlay(widget);
    }
    let panel = window.panel(window.active());
    let list: gtk::Widget = if panel.is_brief() {
        panel.grid().clone().upcast()
    } else {
        panel.view().clone().upcast()
    };
    let covered = crate::window::inline_host::any_active(window) || window.shell_fullscreen();
    if (covered || !list.grab_focus())
        && let Some(widget) = tour
            .previous_focus
            .as_ref()
            .and_then(glib::WeakRef::upgrade)
    {
        widget.grab_focus();
    }
}

fn keep_focus(window: &LcmdWindow) {
    let Some(tour) = current(window) else {
        return;
    };
    if window.visible_dialog().is_some() {
        return;
    }
    let inside = gtk::prelude::GtkWindowExt::focus(window).is_some_and(|focus| {
        focus.is_ancestor(&tour.card) || focus.ancestor(gtk::Popover::static_type()).is_some()
    });
    if !inside {
        tour.next.grab_focus();
    }
}

/// Whether the start has settled: the panels are listed and nothing asks or
/// says anything that the tour would take the focus from.
pub(crate) fn ready(window: &LcmdWindow) -> bool {
    window.is_mapped()
        && !window.is_loading()
        && window.visible_dialog().is_none()
        && !window.main_menu_has_focus()
        && !crate::commands::command_palette::is_open(window)
        && !gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
            .any(|other| other.is_modal() && other.is_visible())
}

/// The plain start of the program: the tour comes by itself for a new user
/// who gave nothing to open. `first_use` is what
/// [`lcmd_core::ConfigStore::is_first_use`] said before anything was written.
pub(crate) fn at_start(window: &LcmdWindow, first_use: bool, initial: &Initial) {
    if first_use && initial.is_empty() {
        start_when_ready(window);
    }
}

/// Shows the tour once the window has listed its folders, no dialog is in
/// the way and nothing is still to be said about a crash.
fn start_when_ready(window: &LcmdWindow) {
    let weak = window.downgrade();
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let Some(window) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if current(&window).is_some() {
            return glib::ControlFlow::Break;
        }
        if !ready(&window) || crate::diagnostics::crash::pending() {
            return glib::ControlFlow::Continue;
        }
        start(&window);
        glib::ControlFlow::Break
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rectangle(x: i32, y: i32, width: i32, height: i32) -> gtk::gdk::Rectangle {
        gtk::gdk::Rectangle::new(x, y, width, height)
    }

    fn inside(area: (i32, i32), card: gtk::gdk::Rectangle) -> bool {
        card.x() >= 0
            && card.y() >= 0
            && card.x() + card.width() <= area.0
            && card.y() + card.height() <= area.1
    }

    #[test]
    fn the_card_goes_beside_below_or_inside_its_target() {
        let area = (1100, 700);
        let place = |target| place(area, Some(target), 380, 200);
        // Below a button at the top, above a bar at the bottom.
        assert_eq!(place(rectangle(4, 4, 32, 32)).y(), 44);
        assert_eq!(place(rectangle(0, 660, 1100, 40)).y(), 452);
        // Inside a large panel.
        assert_eq!(
            place(rectangle(550, 50, 550, 600)),
            rectangle(635, 250, 380, 200)
        );
    }

    #[test]
    fn the_card_stays_inside_whatever_the_target() {
        for area in [(360, 500), (1100, 700), (360, 294)] {
            for x in [-50, 0, 180, 340, 1090] {
                for y in [0, 100, 250, 480] {
                    for (width, height) in [(32, 32), (360, 200), (1100, 600)] {
                        let card = place(area, Some(rectangle(x, y, width, height)), 344, 220);
                        assert!(
                            inside(area, card),
                            "{area:?} {x} {y} {width}x{height}: {card:?}"
                        );
                    }
                }
            }
            assert!(inside(area, place(area, None, 344, 220)));
        }
    }

    #[test]
    fn a_step_names_no_key_its_command_does_not_have() {
        let none = Facts::default();
        for step in 0..STEPS {
            let (_, text) = step_texts(step, &none);
            assert!(!text.contains('{'), "{text}");
            for key in ["F1", "F5", "F6", "Ctrl"] {
                assert!(!text.contains(key), "{text}");
            }
        }
        let all = Facts {
            copy: Some("F5".into()),
            move_to: Some("F6".into()),
            places: Some("Ctrl+D".into()),
            palette: Some("Ctrl+Shift+P".into()),
            help: Some("F1".into()),
            shortcuts: Some("Ctrl+?".into()),
            button_bar: true,
            servers: true,
            ..Facts::default()
        };
        for (step, key) in ["Tab", "F6", "Ctrl+D", "Ctrl+Shift+P", "Ctrl+?"]
            .into_iter()
            .enumerate()
        {
            let (_, text) = step_texts(step, &all);
            assert!(text.contains(key), "{text}");
        }
    }
}
