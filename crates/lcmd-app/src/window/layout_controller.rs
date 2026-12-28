use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::{LayoutConfig, Side};
use libadwaita as adw;
use libadwaita::prelude::*;

/// The width up to which the window is narrow.
const NARROW_WIDTH: f64 = 799.0;
/// The height up to which a narrow window keeps its panels side by side.
const LOW_HEIGHT: f64 = 649.0;
/// The width from which it does: in a narrower one (a phone or a tall strip)
/// panels side by side are too narrow for a name or an error page.
const SIDE_BY_SIDE_WIDTH: f64 = 600.0;

/// When the window is narrow, and whether it is then also too low for stacked
/// panels. Only one breakpoint applies at a time, the last added that matches.
fn narrow_conditions() -> [(adw::BreakpointCondition, bool); 2] {
    use adw::{BreakpointCondition, BreakpointConditionLengthType as Length};
    let length = |kind, value| BreakpointCondition::new_length(kind, value, adw::LengthUnit::Sp);
    let narrow = || length(Length::MaxWidth, NARROW_WIDTH);
    let low = BreakpointCondition::new_and(
        length(Length::MaxHeight, LOW_HEIGHT),
        length(Length::MinWidth, SIDE_BY_SIDE_WIDTH),
    );
    [
        (narrow(), false),
        (BreakpointCondition::new_and(narrow(), low), true),
    ]
}

pub struct LayoutController {
    paned: gtk::Paned,
    config: RefCell<LayoutConfig>,
    narrow: Cell<bool>,
    /// The narrow window is also too low for stacked panels.
    low: Cell<bool>,
    extent: Cell<i32>,
    applying: Cell<bool>,
    pointer_down: Cell<bool>,
    preview: Cell<bool>,
    /// Told when the window becomes narrow or wide again.
    on_narrow: RefCell<Option<Box<dyn Fn()>>>,
}

impl LayoutController {
    pub fn install(
        window: &impl IsA<adw::ApplicationWindow>,
        paned: &gtk::Paned,
        config: LayoutConfig,
    ) -> Rc<Self> {
        let ratio = if config.panel_ratio.is_finite() {
            config.panel_ratio.clamp(0.1, 0.9)
        } else {
            0.5
        };
        let mut config = config;
        config.panel_ratio = ratio;
        let this = Rc::new(Self {
            paned: paned.clone(),
            config: RefCell::new(config),
            narrow: Cell::new(false),
            low: Cell::new(false),
            extent: Cell::new(0),
            applying: Cell::new(false),
            pointer_down: Cell::new(false),
            preview: Cell::new(false),
            on_narrow: RefCell::new(None),
        });
        this.apply_orientation();
        for (condition, low) in narrow_conditions() {
            let breakpoint = adw::Breakpoint::new(condition);
            let weak = Rc::downgrade(&this);
            breakpoint.connect_apply(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.low.set(low);
                    this.set_narrow(true);
                }
            });
            let weak = Rc::downgrade(&this);
            breakpoint.connect_unapply(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.low.set(false);
                    this.set_narrow(false);
                }
            });
            window.add_breakpoint(breakpoint);
        }
        let weak = Rc::downgrade(&this);
        paned.connect_position_notify(move |paned| {
            if let Some(this) = weak.upgrade()
                && !this.applying.get()
                && (this.pointer_down.get() || paned.has_focus())
                && !this.single_panel_visible()
                && this.extent.get() > 0
                && this.extent.get() == this.current_extent()
            {
                this.config.borrow_mut().panel_ratio =
                    (f64::from(paned.position()) / f64::from(this.extent.get())).clamp(0.1, 0.9);
            }
        });
        let pointer = gtk::EventControllerLegacy::new();
        pointer.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&this);
        pointer.connect_event(move |_, event| {
            if let Some(this) = weak.upgrade() {
                // Only a press on the divider: a drag and drop from a list
                // keeps the release, and every later resize would then count.
                match event.event_type() {
                    gtk::gdk::EventType::ButtonPress => {
                        this.pointer_down.set(on_handle(&this.paned, event));
                    }
                    gtk::gdk::EventType::ButtonRelease => this.pointer_down.set(false),
                    _ => {}
                }
            }
            glib::Propagation::Proceed
        });
        paned.add_controller(pointer);
        // `max-position` is recomputed in every size allocation, so it signals a
        // new extent (window resized). No permanent tick callback: it would
        // keep the frame clock running while the application is idle.
        let weak = Rc::downgrade(&this);
        paned.connect_max_position_notify(move |_| {
            if let Some(this) = weak.upgrade() {
                this.settle();
            }
        });
        // In case the first allocation does not change `max-position`. Also
        // when the panels come back from under a page: if they were turned
        // meanwhile (Preferences), GTK moves the divider at the first
        // allocation by the difference of the old width and the new height.
        let weak = Rc::downgrade(&this);
        paned.connect_map(move |_| {
            if let Some(this) = weak.upgrade() {
                this.extent.set(0);
                this.settle_next_frame();
            }
        });
        this
    }

    /// Whether the window is in its narrow layout.
    pub fn is_narrow(&self) -> bool {
        self.narrow.get()
    }

    /// Calls `changed` whenever [`Self::is_narrow`] changes.
    pub fn connect_narrow(&self, changed: impl Fn() + 'static) {
        self.on_narrow.replace(Some(Box::new(changed)));
    }

    fn set_narrow(self: &Rc<Self>, narrow: bool) {
        self.keep_focus();
        self.narrow.set(narrow);
        self.apply_orientation();
        if let Some(changed) = self.on_narrow.borrow().as_ref() {
            changed();
        }
    }

    /// libadwaita unmaps the window's content while a breakpoint changes, and
    /// the focus then goes to the first button of the header bar: give it back
    /// once the focused widget is on screen again.
    fn keep_focus(&self) {
        let Some(root) = self.paned.root() else {
            return;
        };
        let Some(focused) = root.focus().map(|focus| focus.downgrade()) else {
            return;
        };
        let frames = Cell::new(0);
        root.add_tick_callback(move |root, _| {
            let Some(focused) = focused.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !focused.is_mapped() {
                // Not coming back (hidden by the new layout): leave it.
                frames.set(frames.get() + 1);
                return if frames.get() < 10 {
                    glib::ControlFlow::Continue
                } else {
                    glib::ControlFlow::Break
                };
            }
            if root.root().and_then(|root| root.focus()).as_ref() != Some(&focused) {
                focused.grab_focus();
            }
            glib::ControlFlow::Break
        });
    }

    /// Applies the ratio when the extent differs from the one it was applied to.
    fn settle(self: &Rc<Self>) {
        let extent = self.current_extent();
        if extent > 0 && extent != self.extent.get() && !self.single_panel_visible() {
            self.extent.set(extent);
            self.apply_ratio();
            let weak = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = weak.upgrade()
                    && this.extent.get() == this.current_extent()
                    && !this.single_panel_visible()
                {
                    this.apply_ratio();
                }
            });
        }
    }

    /// Settles once in the next frame (after the orientation or the visible
    /// panels changed and the extent was forgotten); a one-shot tick callback.
    fn settle_next_frame(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.paned.add_tick_callback(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.settle();
            }
            glib::ControlFlow::Break
        });
    }

    fn current_extent(&self) -> i32 {
        if self.paned.orientation() == gtk::Orientation::Horizontal {
            self.paned.width()
        } else {
            self.paned.height()
        }
    }

    /// Stacked in a narrow window that is high enough for it: in a low one
    /// (a laptop screen at 150 %) stacked panels show no files.
    fn automatic_orientation(&self) -> gtk::Orientation {
        if self.narrow.get() && !self.low.get() {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        }
    }

    fn apply_orientation(self: &Rc<Self>) {
        let orientation = match self.config.borrow().orientation.as_str() {
            "horizontal" => gtk::Orientation::Horizontal,
            "vertical" => gtk::Orientation::Vertical,
            "auto" => self.automatic_orientation(),
            other => {
                eprintln!("Unknown layout orientation {other:?}; using automatic layout");
                self.automatic_orientation()
            }
        };
        if self.paned.orientation() != orientation {
            self.applying.set(true);
            self.paned.set_orientation(orientation);
            self.applying.set(false);
            self.extent.set(0);
            self.settle_next_frame();
        }
    }

    #[allow(clippy::cast_possible_truncation)]
    fn apply_ratio(&self) {
        self.applying.set(true);
        // The ratio is finite and clamped to 0.1..=0.9, and the extent is an i32.
        self.paned
            .set_position((f64::from(self.extent.get()) * self.config.borrow().panel_ratio) as i32);
        self.applying.set(false);
    }

    pub fn adjust_ratio(&self, delta: f64) {
        let mut config = self.config.borrow_mut();
        config.panel_ratio = (config.panel_ratio + delta).clamp(0.1, 0.9);
        drop(config);
        self.apply_ratio();
    }

    pub fn set_orientation(self: &Rc<Self>, orientation: &str) {
        orientation.clone_into(&mut self.config.borrow_mut().orientation);
        self.apply_orientation();
    }

    /// Show both panels (`"both"`) or only one (`"left"` or `"right"`). The
    /// hidden panel keeps its state and location. Quick view suspends the
    /// restriction while it is open so both panes stay visible.
    pub fn set_visible_panels(self: &Rc<Self>, mode: &str) {
        let mode = match mode {
            "left" | "right" => mode,
            _ => "both",
        };
        mode.clone_into(&mut self.config.borrow_mut().visible_panels);
        self.apply_visibility();
    }

    fn apply_visibility(self: &Rc<Self>) {
        let shown = self.shown_side();
        if let Some(left) = self.paned.start_child() {
            left.set_visible(shown.is_none_or(|side| side == Side::Left));
        }
        if let Some(right) = self.paned.end_child() {
            right.set_visible(shown.is_none_or(|side| side == Side::Right));
        }
        self.extent.set(0);
        self.settle_next_frame();
    }

    /// The only panel currently shown, or `None` while both are (including
    /// during quick view).
    pub fn shown_side(&self) -> Option<Side> {
        if self.preview.get() {
            return None;
        }
        match self.config.borrow().visible_panels.as_str() {
            "left" => Some(Side::Left),
            "right" => Some(Side::Right),
            _ => None,
        }
    }

    /// The configured side, regardless of quick view.
    pub fn configured_side(&self) -> Option<Side> {
        match self.config.borrow().visible_panels.as_str() {
            "left" => Some(Side::Left),
            "right" => Some(Side::Right),
            _ => None,
        }
    }

    fn single_panel_visible(&self) -> bool {
        self.shown_side().is_some()
    }

    pub fn set_preview(self: &Rc<Self>, preview: bool) {
        self.preview.set(preview);
        self.apply_visibility();
    }

    pub fn config(&self) -> LayoutConfig {
        self.config.borrow().clone()
    }

    pub fn displayed_ratio(&self) -> Option<f64> {
        let extent = self.current_extent();
        (extent > 0).then(|| f64::from(self.paned.position()) / f64::from(extent))
    }
}

/// How far from the divider a press still takes hold of it.
const HANDLE_SLACK: f32 = 8.0;

/// Whether `event`, a button press inside `paned`, is on its divider.
fn on_handle(paned: &gtk::Paned, event: &gtk::gdk::Event) -> bool {
    let Some((x, y)) = event.position() else {
        return false;
    };
    let Some(native) = paned.native() else {
        return false;
    };
    let (left, top) = native.surface_transform();
    #[allow(clippy::cast_possible_truncation)]
    let point = gtk::graphene::Point::new((x - left) as f32, (y - top) as f32);
    let Some(point) = native
        .dynamic_cast_ref::<gtk::Widget>()
        .and_then(|native| native.compute_point(paned, &point))
    else {
        return false;
    };
    // The divider is the child that is neither of the two panes.
    let mut child = paned.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if Some(&widget) != paned.start_child().as_ref()
            && Some(&widget) != paned.end_child().as_ref()
            && let Some(bounds) = widget.compute_bounds(paned)
        {
            return bounds
                .inset_r(-HANDLE_SLACK, -HANDLE_SLACK)
                .contains_point(&point);
        }
    }
    false
}
