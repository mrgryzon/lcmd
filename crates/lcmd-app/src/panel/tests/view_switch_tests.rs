//! GUI test: switching between the Full, Brief and thumbnails views keeps the
//! cursor row in view, a jump right after a switch is not undone, and a scroll
//! the user makes afterwards stays.
//! Ignored: each must run in its own process on an isolated X11 display.

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gtk::prelude::*;
use lcmd_core::{AppState, Location, Msg, Side};
use libadwaita as adw;

use crate::panel::PanelView;
use crate::window::{LcmdWindow, WindowOptions};

const ENTRIES: u32 = 400;
const MODES: [&str; 3] = ["full", "brief", "thumbnails"];

fn pump(duration: Duration) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn pump_until(what: &str, predicate: &dyn Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !predicate() && Instant::now() < deadline {
        pump(Duration::from_millis(5));
    }
    assert!(predicate(), "timed out waiting for {what}");
}

fn list(panel: &PanelView) -> gtk::Widget {
    if panel.is_brief() {
        panel.grid().upcast()
    } else {
        panel.view().upcast()
    }
}

fn scroll_window(panel: &PanelView) -> gtk::ScrolledWindow {
    list(panel)
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast()
        .expect("a scrolled list")
}

/// Whether the row or tile showing `name` lies completely in the viewport.
fn row_visible(panel: &PanelView, name: &str) -> bool {
    let scroll = scroll_window(panel);
    let height = f64::from(scroll.height());
    let mut widgets = vec![list(panel)];
    while let Some(widget) = widgets.pop() {
        if widget
            .downcast_ref::<gtk::Label>()
            .is_some_and(|label| label.text() == name && label.is_mapped())
            && let Some(bounds) = widget.compute_bounds(&scroll)
        {
            let top = f64::from(bounds.y());
            return top >= 0.0 && top + f64::from(bounds.height()) <= height + 0.5;
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            widgets.push(widget);
        }
    }
    false
}

/// The name shown in the row at `position` (the parent row comes first).
fn name_at(position: u32) -> String {
    position
        .checked_sub(1)
        .map_or_else(|| "..".to_owned(), |index| format!("d{index:03}"))
}

#[test]
#[ignore = "requires a graphical display and a dedicated GTK thread"]
fn switching_the_view_keeps_the_cursor_row_in_view() {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    adw::init().unwrap();
    gio::resources_register_include!("lcmd.gresource").unwrap();
    let directory = std::env::temp_dir().join(format!("lcmd-view-switch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    for index in 0..ENTRIES {
        std::fs::create_dir_all(directory.join(format!("d{index:03}"))).unwrap();
    }
    let application = adw::Application::builder()
        .application_id("io.github.mrgryzon.lcmd.viewswitchtest")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.register(None::<&gio::Cancellable>).unwrap();
    let location = Location::local(&directory);
    let window = LcmdWindow::new(
        &application,
        AppState::new(location.clone(), location),
        WindowOptions {
            show_parent: true,
            parallelism: 1,
            config: lcmd_core::Config::default(),
            config_store: Rc::new(RefCell::new(None)),
        },
    );
    window.set_default_size(1100, 700);
    window.present();
    let mut failures = Vec::new();
    for side in [Side::Left, Side::Right] {
        window.dispatch(Msg::SwitchActiveTo(side));
        let panel = window.panel(side);
        pump_until("listing", &|| panel.selection().n_items() == ENTRIES + 1);
        for from in MODES {
            for to in MODES.into_iter().filter(|to| *to != from) {
                for position in [0, 200, ENTRIES] {
                    let context = format!("{side:?} {from} to {to}, row {position}");
                    window.dispatch(Msg::SetViewMode(from.into()));
                    list(panel).grab_focus();
                    window.move_selection(i64::from(position), true);
                    let name = name_at(position);
                    pump_until(&format!("{context}: start"), &|| row_visible(panel, &name));
                    pump(Duration::from_millis(100));
                    window.dispatch(Msg::SetViewMode(to.into()));
                    pump(Duration::from_millis(400));
                    if !row_visible(panel, &name) {
                        failures.push(format!("{context}: not in view after the switch"));
                    }
                    // A scroll made with the wheel stays.
                    let adjustment = scroll_window(panel).vadjustment();
                    let max = adjustment.upper() - adjustment.page_size();
                    let away = if adjustment.value() > max / 2.0 {
                        adjustment.value() - 300.0
                    } else {
                        adjustment.value() + 300.0
                    };
                    adjustment.set_value(away);
                    let away = adjustment.value();
                    pump(Duration::from_millis(300));
                    // GTK may move the frame by the rounding of its row heights.
                    if (adjustment.value() - away).abs() > 40.0 {
                        failures.push(format!(
                            "{context}: scroll {away} undone, now {}",
                            adjustment.value()
                        ));
                    }
                }
                // A jump made at once after the switch is not undone.
                let context = format!("{side:?} {from} to {to}, jump");
                window.dispatch(Msg::SetViewMode(from.into()));
                list(panel).grab_focus();
                window.move_selection(1, true);
                pump_until(&format!("{context}: start"), &|| row_visible(panel, "d000"));
                pump(Duration::from_millis(100));
                window.dispatch(Msg::SetViewMode(to.into()));
                list(panel).grab_focus();
                window.move_selection(301, true);
                pump(Duration::from_millis(400));
                if !row_visible(panel, "d300") {
                    failures.push(format!("{context}: not in view"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    window.close();
    let _ = std::fs::remove_dir_all(&directory);
}
