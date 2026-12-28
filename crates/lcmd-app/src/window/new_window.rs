//! A second (third, …) main window: the "New window" command and
//! `lcmd --new-window`.
//!
//! The windows share the application's job queue, settings and histories (see
//! [`crate::operations::AppJobs`]); each has its own panels, tabs and
//! geometry, which the session saves per window.

use gtk::prelude::*;
use lcmd_core::{Location, Side};
use libadwaita as adw;

use crate::launch::open::{Initial, Target};
use crate::window::LcmdWindow;

/// Opens a new main window next to `from` and shows it.
///
/// Each panel starts in the folder the same panel of `from` shows (the home
/// folder when that is not a plain folder, as for a search result or an
/// archive), with one tab, and the same active side. The locations in
/// `initial` (`--new-window FOLDER`) replace those, with the same meaning as
/// on the command line: the first is the left panel, the second the right
/// one, more become tabs of the right panel.
pub(crate) fn open(from: &LcmdWindow, initial: &Initial) -> Option<LcmdWindow> {
    let app = from.application().and_downcast::<adw::Application>()?;
    let config = from.config_snapshot();
    let home = Location::local(glib::home_dir());
    let start = |target: &Option<Target>, side: Side| {
        let location = match target {
            Some(target) => target.location.clone(),
            None => from.location(side),
        };
        match location {
            Location::Local(_) => crate::application::absolute(location),
            // Remote targets are mounted once the window exists (see `apply_cold`).
            _ => home.clone(),
        }
    };
    let mut state = crate::application::fresh_state(
        &config,
        &start(&initial.left, Side::Left),
        &start(&initial.right, Side::Right),
    );
    state.active = initial.active_side().unwrap_or_else(|| from.active());
    let window = crate::application::build_window(&app, &from.config_store(), state);
    if !from.is_maximized() && !from.is_fullscreen() {
        window.set_default_size(from.width(), from.height());
    }
    window.present();
    crate::launch::open::apply_cold(&window, initial);
    crate::network::cloud::restore(&window);
    Some(window)
}
