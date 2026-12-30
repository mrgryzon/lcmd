//! The context menu of the system, on Windows only: the menu Explorer shows,
//! with the entries other programs add (7-Zip, Git, a virus scanner, …).
//!
//! It is shown by a program of its own beside `lcmd.exe`, as those entries are
//! libraries of other programs that may crash or hang (crate
//! `lcmd-shellmenu`, whose [`client`] starts it). What is chosen there runs
//! outside lcmd's jobs and Undo; the panels are reloaded after it.
//!
//! It is reached by a right click, if `general.right_click` says so, by the
//! entry "System menu" of lcmd's menu and by the command `win.system-menu`.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_app::command_surfaces::system_menu_offered;
use lcmd_core::{Entry, Location, Msg, Side};
use lcmd_shellmenu::client::{self, Ending, Event, Helper};
use lcmd_shellmenu::protocol::{Anchor, Kind, Request, Trouble, path_units};

use super::Interactions;
use crate::i18n::{Fill, gettext};
use crate::window::LcmdWindow;
use crate::window::notice::Notice;

/// The action of the entry in lcmd's menu.
const ENTRY_ACTION: &str = "context-system-menu";
/// The messages replace each other.
const NOTICE: &str = "system-menu";

/// The system's menus of a window.
#[derive(Default)]
pub(super) struct SystemMenus {
    /// What the entry of lcmd's open menu is for.
    entry: RefCell<Option<Request>>,
    /// The one asked for last.
    latest: RefCell<Helper>,
    /// Commands chosen in these menus that are not over yet.
    working: Cell<u32>,
    /// A command may have changed the folders since the panels were reloaded.
    stale: Cell<bool>,
}

impl Interactions {
    pub(super) fn install_system_menu(self: &Rc<Self>, window: &LcmdWindow) {
        if !system_menu_offered() {
            return;
        }
        let action = gio::SimpleAction::new(ENTRY_ACTION, None);
        let weak = Rc::downgrade(self);
        action.connect_activate(move |_, _| {
            if let Some(interactions) = weak.upgrade() {
                let request = interactions.system_menu.entry.take();
                if let Some(request) = request {
                    interactions.start_system_menu(&request);
                }
            }
        });
        window.add_action(&action);
        // A dialog of a chosen command, such as the question before deleting,
        // is another program's window: the user comes back from it.
        let weak = Rc::downgrade(self);
        window.connect_is_active_notify(move |window| {
            if window.is_active()
                && let Some(interactions) = weak.upgrade()
                && interactions.system_menu.stale.get()
            {
                let working = interactions.system_menu.working.get() > 0;
                interactions.system_menu.stale.set(working);
                refresh_local_panels(window);
            }
        });
    }

    /// Adds the entry "System menu" to lcmd's `menu` for `entry` (or the empty
    /// space) of `side`, where the system has a menu and the setting wants it: at
    /// the end of `more`, the submenu "More", or of a menu without one. `point` of
    /// the panel is where both open.
    pub(super) fn append_system_menu(
        &self,
        menu: &gio::Menu,
        more: Option<&gio::Menu>,
        side: Side,
        entry: Option<&Entry>,
        point: (f64, f64),
    ) {
        self.system_menu.entry.take();
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if !window.config_snapshot().general.right_click.has_entry(true) {
            return;
        }
        let Some(request) = request(&window, side, entry, point) else {
            return;
        };
        *self.system_menu.entry.borrow_mut() = Some(request);
        let own = gio::Menu::new();
        let section = more.unwrap_or(&own);
        section.append(
            // Translators: the context menu of Windows itself, as Explorer shows it.
            Some(&gettext("System menu")),
            Some(&format!("win.{ENTRY_ACTION}")),
        );
        if more.is_none() {
            menu.append_section(None, &own);
        }
    }

    /// Opens the menu of the system for `entry` (and the marked items, if it is
    /// one of them) or for the empty space of `side`, at `point` of the panel.
    /// False where the system has none.
    pub(crate) fn open_system_menu(
        self: &Rc<Self>,
        side: Side,
        entry: Option<&Entry>,
        point: (f64, f64),
    ) -> bool {
        let Some(request) = self
            .window
            .upgrade()
            .and_then(|window| request(&window, side, entry, point))
        else {
            return false;
        };
        if let Some(open) = self.context_popover() {
            open.popdown();
        }
        self.start_system_menu(&request);
        true
    }

    fn start_system_menu(self: &Rc<Self>, request: &Request) {
        // A menu that is still to come would open over the new one.
        self.system_menu.latest.take().abandon();
        let Some(program) = helper_program() else {
            self.system_menu_notice(
                gettext(
                    "The system menu could not be opened: {program} is missing from the folder of lcmd",
                )
                .fill(&[("program", &client::PROGRAM)]),
            );
            return;
        };
        let mut command = Command::new(&program);
        // Not the folder of the files, which could not be renamed or ejected then.
        if let Some(folder) = program.parent() {
            command.current_dir(folder);
        }
        lcmd_core::platform::host_env::restore_host_env(&mut command);
        let (sender, events) = async_channel::unbounded();
        let started = client::start(
            command,
            request,
            client::time_limit(request),
            move |event| {
                // The window may be closed: the command goes on without it.
                let _ = sender.send_blocking(event);
            },
        );
        match started {
            Ok(helper) => *self.system_menu.latest.borrow_mut() = helper,
            Err(error) => {
                self.system_menu_event(&Event::Ended(Ending::NotStarted(error.to_string())), false);
                return;
            }
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let mut chosen = false;
            while let Ok(event) = events.recv().await {
                let Some(interactions) = weak.upgrade() else {
                    return;
                };
                interactions.system_menu_event(&event, chosen);
                chosen |= event == Event::Chosen;
            }
        });
    }

    /// `chosen`: a command of this menu had been chosen before.
    fn system_menu_event(&self, event: &Event, chosen: bool) {
        let state = &self.system_menu;
        let changed = match event {
            Event::Shown => false,
            Event::Chosen => {
                state.working.set(state.working.get() + 1);
                state.stale.set(true);
                true
            }
            Event::Ended(ending) => {
                if chosen {
                    state.working.set(state.working.get().saturating_sub(1));
                }
                if let Some(message) = message(ending) {
                    self.system_menu_notice(message);
                }
                chosen
            }
        };
        if changed && let Some(window) = self.window.upgrade() {
            refresh_local_panels(&window);
        }
    }

    fn system_menu_notice(&self, message: String) {
        if let Some(window) = self.window.upgrade() {
            window.notify(Notice::new(message).high().replacing(NOTICE));
        }
    }
}

/// What the user is told about the end of a menu; nothing after one that did
/// what it should.
fn message(ending: &Ending) -> Option<String> {
    let code = |code: u32| format!("0x{code:08X}");
    Some(match ending {
        // A command that fails (or is cancelled) says so itself.
        Ending::Closed | Ending::Done | Ending::Failed(Trouble::Command, _) => return None,
        Ending::NotStarted(error) => {
            gettext("The system menu could not be opened: {error}").fill(&[("error", error)])
        }
        Ending::NoAnswer => gettext(
            "The system menu did not open in time. A program that adds entries to it may be stuck.",
        ),
        Ending::Crashed { chosen: false } => gettext(
            "The system menu ended unexpectedly. A program that adds entries to it may have crashed.",
        ),
        Ending::Crashed { chosen: true } => {
            gettext("What you chose in the system menu ended unexpectedly and may be unfinished")
        }
        Ending::Failed(Trouble::Items, _) => gettext(
            "The system menu could not be opened: the system does not find the files. They may have been moved or deleted.",
        ),
        Ending::Failed(Trouble::Foreground, _) => gettext(
            "The system menu was closed because another window kept the keyboard. Try again.",
        ),
        Ending::Failed(Trouble::Menu | Trouble::Request, number) => {
            // Translators: {code} is an error number of Windows.
            gettext("The system menu could not be opened (error {code})")
                .fill(&[("code", &code(*number))])
        }
    })
}

/// The panels that show local folders: nothing else can have changed.
fn refresh_local_panels(window: &LcmdWindow) {
    for side in [Side::Left, Side::Right] {
        if matches!(window.location(side), Location::Local(_)) {
            let tab_id = window.active_tab_id(side);
            window.dispatch(Msg::RefreshTab { side, tab_id });
        }
    }
}

/// What to ask the system for; `None` where it has no menu.
fn request(
    window: &LcmdWindow,
    side: Side,
    entry: Option<&Entry>,
    point: (f64, f64),
) -> Option<Request> {
    if !system_menu_offered() {
        return None;
    }
    let (kind, locations) = match entry {
        None => (Kind::Background, vec![window.location(side)]),
        // It only summarises, there is no such file.
        Some(entry) if crate::tools::usage_view::is_others_entry(entry) => return None,
        Some(entry) => {
            let marked = !window.operation_marks(side, &[entry.key()]).is_empty();
            let locations = if marked {
                window
                    .marked_entries(side)
                    .iter()
                    .map(|entry| entry.location.clone())
                    .collect()
            } else {
                vec![entry.location.clone()]
            };
            (Kind::Items, locations)
        }
    };
    Request::new(kind, anchor(window, side, point), local_paths(&locations)?).ok()
}

/// The paths for the shell; `None` if any is not a local or network path.
fn local_paths(locations: &[Location]) -> Option<Vec<Vec<u16>>> {
    locations
        .iter()
        .map(|location| match location {
            Location::Local(path) => path_units(path),
            _ => None,
        })
        .collect()
}

/// `point` of the panel of `side` as the helper takes it: in physical pixels
/// of the window, which only Windows can place on the screen.
fn anchor(window: &LcmdWindow, side: Side, (x, y): (f64, f64)) -> Anchor {
    #[allow(clippy::cast_possible_truncation)]
    let point = gtk::graphene::Point::new(x as f32, y as f32);
    let place = handle(window)
        .zip(window.surface())
        .zip(window.panel(side).compute_point(window, &point));
    let Some(((handle, surface), point)) = place else {
        return Anchor::Pointer;
    };
    let (x, y) = pixels(
        (f64::from(point.x()), f64::from(point.y())),
        window.surface_transform(),
        surface.scale(),
    );
    Anchor::Window { handle, x, y }
}

/// A point of a window's content in physical pixels of its surface, which also
/// has the shadow around the content, at `offset`.
#[allow(clippy::cast_possible_truncation)]
fn pixels((x, y): (f64, f64), offset: (f64, f64), scale: f64) -> (i32, i32) {
    (
        ((x + offset.0) * scale).round() as i32,
        ((y + offset.1) * scale).round() as i32,
    )
}

#[cfg(windows)]
fn handle(window: &LcmdWindow) -> Option<i64> {
    i64::try_from(crate::window::window_state::hwnd(window)?).ok()
}

/// For the tests: any window.
#[cfg(not(windows))]
#[allow(clippy::unnecessary_wraps)]
fn handle(_window: &LcmdWindow) -> Option<i64> {
    Some(1)
}

/// The helper beside this program, and only there.
#[cfg(not(test))]
fn helper_program() -> Option<PathBuf> {
    client::beside(&std::env::current_exe().ok()?)
}

#[cfg(test)]
use seam::helper_program;

/// A stand-in for the helper.
#[cfg(test)]
pub(crate) mod seam {
    use super::PathBuf;
    use std::cell::RefCell;

    thread_local! {
        static PROGRAM: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    pub(super) fn helper_program() -> Option<PathBuf> {
        PROGRAM.with_borrow(Clone::clone)
    }

    /// The program that plays the helper from now on; `None`: it is missing.
    pub(crate) fn play_helper(program: Option<PathBuf>) {
        PROGRAM.set(program);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_paths_have_a_system_menu() {
        let local = |path: &str| Location::Local(PathBuf::from(path));
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let file = local(&format!("{root}a.txt"));
        let remote = Location::Remote {
            uri: "sftp://host/a.txt".to_owned(),
        };
        assert_eq!(
            local_paths(std::slice::from_ref(&file)),
            Some(vec![r"C:\a.txt".encode_utf16().collect()])
        );
        assert_eq!(local_paths(std::slice::from_ref(&remote)), None);
        assert_eq!(local_paths(&[file, remote]), None);
        assert_eq!(local_paths(&[lcmd_core::trash::root()]), None);
    }

    #[test]
    fn points_are_physical_pixels_of_the_surface() {
        assert_eq!(pixels((100.0, 50.0), (0.0, 0.0), 1.0), (100, 50));
        assert_eq!(pixels((100.0, 50.0), (14.0, 12.0), 1.0), (114, 62));
        assert_eq!(pixels((100.0, 50.0), (14.0, 12.0), 1.5), (171, 93));
        assert_eq!(pixels((-3.4, 0.0), (0.0, 0.0), 2.0), (-7, 0));
    }

    #[test]
    fn only_what_went_wrong_is_told() {
        for quiet in [
            Ending::Closed,
            Ending::Done,
            Ending::Failed(Trouble::Command, 0x8007_04C7),
        ] {
            assert_eq!(message(&quiet), None, "{quiet:?}");
        }
        for told in [
            Ending::NotStarted("denied".to_owned()),
            Ending::NoAnswer,
            Ending::Crashed { chosen: false },
            Ending::Crashed { chosen: true },
            Ending::Failed(Trouble::Items, 0),
            Ending::Failed(Trouble::Foreground, 0),
            Ending::Failed(Trouble::Request, 0),
        ] {
            assert!(message(&told).is_some(), "{told:?}");
        }
        let text = message(&Ending::Failed(Trouble::Menu, 0x8007_0005)).unwrap();
        assert!(text.contains("0x80070005"), "{text}");
    }
}
