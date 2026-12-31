//! The info bar of a disk usage panel: summary of the view, quick toggles for the
//! view options (no rescan), and the progress of a running scan.
//!
//! The bar sits above the list of every tab content and is visible only while the tab
//! shows a `usage:` location or a scan started from it is running. The logic behind
//! it lives in `crate::tools::usage_view`.

use std::cell::Cell;
use std::rc::Rc;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::disk_usage::{SizeMeasure, UsageMode};
use lcmd_core::{Location, n_};

use super::PanelView;
use crate::i18n::gettext;
use crate::tools::usage_view::{UsageAction, UsageInfo};

/// Entries of the "mode" drop-down, in the order of [`mode_index`].
const MODES: [&str; 2] = [n_!("Direct children"), n_!("Biggest items at any level")];
/// Entries of the "size" drop-down, in the order of [`measure_index`].
const MEASURES: [&str; 2] = [n_!("File size"), n_!("Disk usage")];

/// The drop-down entries in the interface language.
fn translated(entries: &[&str]) -> Vec<String> {
    entries.iter().map(|entry| gettext(entry)).collect()
}

fn mode_index(mode: UsageMode) -> u32 {
    match mode {
        UsageMode::Children => 0,
        UsageMode::AnyLevel => 1,
    }
}

fn measure_index(measure: SizeMeasure) -> u32 {
    match measure {
        SizeMeasure::Apparent => 0,
        SizeMeasure::Allocated => 1,
    }
}

#[derive(Clone)]
pub(super) struct UsageBar {
    root: gtk::Box,
    summary: gtk::Label,
    spinner: libadwaita::Spinner,
    cancel: gtk::Button,
    controls: gtk::FlowBox,
    mode: gtk::DropDown,
    top: gtk::SpinButton,
    measure: gtk::DropDown,
    rescan: gtk::Button,
    leave: gtk::Button,
    /// Set while the widgets are updated from code, to ignore their signals.
    syncing: Rc<Cell<bool>>,
}

fn named<W: IsA<gtk::Widget>>(widget: &W, name: &str, tooltip: &str) -> W {
    widget.set_widget_name(name);
    widget.set_tooltip_text(Some(tooltip));
    widget.clone()
}

impl UsageBar {
    #[allow(clippy::too_many_lines)]
    pub(super) fn new(panel: &PanelView) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 4);
        root.add_css_class("usage-bar");
        root.set_widget_name("usage-bar");
        root.set_visible(false);

        let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let spinner = libadwaita::Spinner::new();
        spinner.set_size_request(16, 16);
        spinner.set_visible(false);
        let summary = gtk::Label::new(None);
        summary.set_widget_name("usage-summary");
        summary.set_xalign(0.0);
        summary.set_hexpand(true);
        summary.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        summary.add_css_class("usage-summary");
        let cancel = named(
            &gtk::Button::with_label(&gettext("Cancel")),
            "usage-cancel",
            &gettext("Cancel the scan (Esc)"),
        );
        cancel.set_visible(false);
        head.append(&spinner);
        head.append(&summary);
        head.append(&cancel);

        // The view options wrap onto further lines when the panel is narrow, so the
        // bar never asks for more width than the list below it; Rescan and Close sit
        // in the first line, next to the summary, which ellipsizes.
        let controls = gtk::FlowBox::new();
        controls.set_selection_mode(gtk::SelectionMode::None);
        controls.set_homogeneous(false);
        controls.set_column_spacing(8);
        controls.set_row_spacing(4);
        controls.set_max_children_per_line(8);
        // Filling the width (not `Start`): GTK 4.14's flow box asks for the width
        // of one child only, so it would wrap every control onto its own line
        // even in a wide panel; when given the width, it fills the lines.
        controls.set_halign(gtk::Align::Fill);
        let mode = named(
            &gtk::DropDown::from_strings(
                &translated(&MODES)
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
            ),
            "usage-mode",
            &gettext("What the list shows"),
        );
        let top_label = gtk::Label::new(Some(&gettext("Biggest")));
        top_label.set_mnemonic_widget(None::<&gtk::Widget>);
        let top = named(
            &gtk::SpinButton::with_range(
                crate::tools::usage_view::top_bounds().0,
                crate::tools::usage_view::top_bounds().1,
                1.0,
            ),
            "usage-top",
            &gettext("How many items to list before Others"),
        );
        top.set_width_chars(4);
        let measure = named(
            &gtk::DropDown::from_strings(
                &translated(&MEASURES)
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
            ),
            "usage-measure",
            &gettext("Which size to add up"),
        );
        let rescan = named(
            &gtk::Button::from_icon_name("view-refresh-symbolic"),
            "usage-rescan",
            &gettext("Scan the folder again"),
        );
        let top_group = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        top_group.append(&top_label);
        top_group.append(&top);
        for widget in [
            mode.upcast_ref::<gtk::Widget>(),
            top_group.upcast_ref(),
            measure.upcast_ref(),
        ] {
            controls.append(widget);
            // Focus goes to the controls themselves, not to their flow box cells.
            if let Some(cell) = widget.parent() {
                cell.set_focusable(false);
            }
        }
        let leave = named(
            &gtk::Button::from_icon_name("window-close-symbolic"),
            "usage-leave",
            &gettext("Leave results view (Esc)"),
        );
        leave.add_css_class("flat");
        head.append(&rescan);
        head.append(&leave);

        root.append(&head);
        root.append(&controls);

        let bar = Self {
            root,
            summary,
            spinner,
            cancel,
            controls,
            mode,
            top,
            measure,
            rescan,
            leave,
            syncing: Rc::new(Cell::new(false)),
        };
        bar.connect(panel);
        bar
    }

    fn connect(&self, panel: &PanelView) {
        let send = |panel: &PanelView, syncing: &Rc<Cell<bool>>| {
            let weak = panel.downgrade();
            let syncing = syncing.clone();
            move |action: UsageAction| {
                if !syncing.get()
                    && let Some(panel) = weak.upgrade()
                {
                    crate::tools::usage_view::bar_action(&panel, &action);
                }
            }
        };
        let mode = send(panel, &self.syncing);
        self.mode.connect_selected_notify(move |dropdown| {
            mode(UsageAction::Mode(if dropdown.selected() == 1 {
                UsageMode::AnyLevel
            } else {
                UsageMode::Children
            }));
        });
        let measure = send(panel, &self.syncing);
        self.measure.connect_selected_notify(move |dropdown| {
            measure(UsageAction::Measure(if dropdown.selected() == 1 {
                SizeMeasure::Allocated
            } else {
                SizeMeasure::Apparent
            }));
        });
        let top = send(panel, &self.syncing);
        self.top.connect_value_changed(move |spin| {
            top(UsageAction::Top(
                spin.value_as_int().max(1).unsigned_abs() as usize
            ));
        });
        let rescan = send(panel, &self.syncing);
        self.rescan
            .connect_clicked(move |_| rescan(UsageAction::Rescan));
        let leave = send(panel, &self.syncing);
        self.leave
            .connect_clicked(move |_| leave(UsageAction::Leave));
        let cancel = send(panel, &self.syncing);
        self.cancel
            .connect_clicked(move |_| cancel(UsageAction::Cancel));
    }

    /// Shows the view `info` describes and/or the running scan `scan`.
    fn update(&self, info: Option<&UsageInfo>, scan: Option<&str>) {
        self.root.set_visible(info.is_some() || scan.is_some());
        let running = scan.is_some();
        self.spinner.set_visible(running);
        self.cancel.set_visible(running);
        self.controls.set_visible(info.is_some());
        self.controls.set_sensitive(!running);
        self.rescan.set_visible(info.is_some());
        self.leave.set_visible(info.is_some());
        self.rescan.set_sensitive(!running);
        self.leave.set_sensitive(!running);
        let text = scan.or(info.map(|info| info.text.as_str())).unwrap_or("");
        if self.summary.text() != text {
            self.summary.set_text(text);
        }
        self.summary
            .set_tooltip_text(info.map(|info| info.tooltip.as_str()).filter(|_| !running));
        if let Some(info) = info {
            self.syncing.set(true);
            self.mode.set_selected(mode_index(info.view.mode));
            self.measure.set_selected(measure_index(info.view.measure));
            let top = f64::from(u32::try_from(info.view.top).unwrap_or(u32::MAX));
            if (self.top.value() - top).abs() > f64::EPSILON {
                self.top.set_value(top);
            }
            self.syncing.set(false);
        }
    }
}

impl PanelView {
    /// Builds the bar and puts it above the list. Called once, when the panel is made.
    pub(super) fn install_usage_bar(&self) {
        let bar = UsageBar::new(self);
        self.insert_child_after(&bar.root, Some(&*self.imp().tab_view));
        // Esc cancels a scan started from this tab.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = self.downgrade();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let handled = key == gtk::gdk::Key::Escape
                && modifiers.is_empty()
                && weak
                    .upgrade()
                    .is_some_and(|panel| crate::tools::usage_view::escape(&panel));
            if handled {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        self.add_controller(keys);
        let _ = self.imp().usage.set(bar);
    }

    /// Shows or updates the usage bar for `location` (called whenever the tab renders).
    pub(super) fn usage_sync(&self, location: &Location) {
        let imp = self.imp();
        let Some(bar) = imp.usage.get() else {
            return;
        };
        let info = crate::tools::usage_view::info(location);
        bar.update(info.as_ref(), imp.usage_scan.borrow().as_deref());
    }

    /// Progress text of a scan started from this tab (`None` when none runs).
    pub(crate) fn set_usage_scan(&self, text: Option<String>) {
        let content = self.active_content();
        if content != *self {
            content.set_usage_scan(text);
            return;
        }
        *self.imp().usage_scan.borrow_mut() = text;
        let location = self.imp().location.borrow().clone();
        if let Some(location) = location {
            self.usage_sync(&location);
        } else if let Some(bar) = self.imp().usage.get() {
            bar.update(None, self.imp().usage_scan.borrow().as_deref());
        }
    }

    /// Whether the shown tab says that a scan runs.
    #[cfg(test)]
    pub(crate) fn usage_scan_shown(&self) -> bool {
        self.active_content().imp().usage_scan.borrow().is_some()
    }
}
