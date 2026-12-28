use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gtk::prelude::*;
use lcmd_core::n_;
use lcmd_core::viewer::SpooledFile;
use lcmd_core::viewer::navigation::{adjacent_file, adjacent_matching, is_image_name, is_viewable};
use lcmd_core::{CancelToken, Entry, EntryKey, Location, MarkSet, Side, ViewPlace};

use crate::i18n::{Fill, gettext};
use crate::viewer::full_screen::FullScreen;
use crate::viewer::member_load::{self, CloseFn};
use crate::viewer::navigation::{self, NavControls};
use crate::viewer::view_memory::ViewMemory;
use crate::viewer::viewer_widget::{MemberSource, ViewerMode, ViewerWidget};
use crate::window::LcmdWindow;

const DEBOUNCE: Duration = Duration::from_millis(100);
/// A Quick view load that takes longer than this shows a spinner in the
/// corner (the previous preview stays until the new one is ready).
const SPINNER_DELAY: Duration = Duration::from_millis(300);
/// The longest the previous preview waits for the next one; then the new one
/// is shown as far as it got.
const READY_LIMIT: Duration = Duration::from_millis(1500);

/// The file of an archive, disk image or remote place that F3 reads through
/// the VFS (a bounded stream), not from a local path.
fn vfs_file(entry: &Entry) -> Option<Location> {
    (is_viewable(entry)
        && matches!(
            entry.location,
            Location::Archive { .. } | Location::Remote { .. }
        ))
    .then(|| entry.location.clone())
}

fn local_file(entry: &Entry) -> Option<PathBuf> {
    if !is_viewable(entry) {
        return None;
    }
    match &entry.location {
        Location::Local(path) => Some(path.clone()),
        _ => None,
    }
}

/// What a viewer opened from a panel steps through with the keys for the
/// next and previous file: a copy, taken when the viewer opened, of the
/// panel's entries in its order and of its marks.
struct PanelFiles {
    side: Side,
    entries: Vec<Arc<Entry>>,
    marks: MarkSet,
}

/// The file a viewer opens on and, when it was opened from a panel, the
/// files around it.
struct Opening {
    current: Location,
    panel: Option<PanelFiles>,
}

pub fn open_viewer(window: &LcmdWindow) {
    let side = window.active();
    let panel = window.panel(side);
    let Some(selected) = panel.selected_entry() else {
        return;
    };
    if crate::archives::archive_open::refuse_special(window, &selected) {
        return;
    }
    if vfs_file(&selected).is_none() && local_file(&selected).is_none() {
        return;
    }
    open_session(
        window,
        Opening {
            current: selected.location.clone(),
            panel: Some(PanelFiles {
                side,
                entries: panel.entries(),
                marks: window.marks_of(side),
            }),
        },
    );
}

/// The next and previous file keys of a viewer moved the panel's cursor: once
/// the focus is back in the panel, the frame goes to that row, not to the one
/// it was on.
fn frame_to_cursor(window: &glib::object::WeakRef<LcmdWindow>) {
    let window = window.clone();
    glib::idle_add_local_once(move || {
        let Some(window) = window.upgrade() else {
            return;
        };
        if crate::window::inline_host::any_active(&window) {
            return;
        }
        if window.is_active() {
            window.panel(window.active()).focus_cursor_row();
            return;
        }
        // A list moves its focus only in the active window, which the main
        // one is not yet when a viewer window has just closed.
        let handler = Rc::new(RefCell::new(None::<glib::SignalHandlerId>));
        let once = Rc::clone(&handler);
        let id = window.connect_is_active_notify(move |window| {
            if window.is_active() {
                if let Some(id) = once.borrow_mut().take() {
                    window.disconnect(id);
                }
                frame_to_cursor(&window.downgrade());
            }
        });
        handler.replace(Some(id));
    });
}

/// For a viewer in its own window: remembers the focused panel widget and
/// returns the function that puts the focus back once the viewer window has
/// closed. The main window can lose its focus widget while another window
/// of the application is shown over it, and then falls back to the header
/// bar.
fn remember_panel_focus(window: &LcmdWindow) -> impl Fn() + 'static {
    let previous = gtk::prelude::GtkWindowExt::focus(window).map(|widget| widget.downgrade());
    let weak = window.downgrade();
    move || {
        let (previous, weak) = (previous.clone(), weak.clone());
        glib::idle_add_local_once(move || {
            let Some(window) = weak.upgrade() else { return };
            let in_panels = |widget: &gtk::Widget| {
                [Side::Left, Side::Right]
                    .into_iter()
                    .any(|side| is_within(widget, window.panel(side)))
            };
            if inline_viewer_active(&window)
                || crate::window::inline_host::any_active(&window)
                || gtk::prelude::GtkWindowExt::focus(&window).is_some_and(|f| in_panels(&f))
            {
                return;
            }
            match previous
                .as_ref()
                .and_then(glib::WeakRef::upgrade)
                .filter(|widget| in_panels(widget) && widget.is_mapped())
            {
                Some(widget) if widget.grab_focus() => {}
                _ => window.focus_active_panel(),
            }
        });
    }
}

pub(crate) fn open_location(window: &LcmdWindow, location: &Location) {
    let viewable = match location {
        Location::Local(path) => path.is_file(),
        Location::Archive { .. } | Location::Remote { .. } => true,
        Location::Virtual { .. } => false,
    };
    if viewable {
        open_session(
            window,
            Opening {
                current: location.clone(),
                panel: None,
            },
        );
    }
}

fn inline_requested(window: &LcmdWindow) -> bool {
    window.config_snapshot().viewer.open_in == lcmd_core::ViewerOpenIn::WindowOverlay
}

/// What a viewer host (separate window or inline page) provides to the
/// content it shows.
#[derive(Clone)]
struct Host {
    window: glib::object::WeakRef<LcmdWindow>,
    /// What the viewer is in. Weak: handlers of the widgets in it and of the
    /// container itself hold the host, and would keep all of them for good.
    container: glib::object::WeakRef<gtk::Box>,
    set_title: Rc<dyn Fn(&str)>,
    close: CloseFn,
    /// Puts the keyboard focus into the content after a file has been
    /// replaced by the next one.
    focus: Rc<dyn Fn()>,
}

/// Lets the viewer use and keep the views remembered per file type.
fn attach_view_memory(viewer: &ViewerWidget, window: &LcmdWindow, place: ViewPlace) {
    viewer.set_view_memory(ViewMemory::new(window, place));
}

/// Starts the viewer with the configured line wrapping and remembers a change
/// the user makes (button or `W`) in `[viewer] wrap_lines`.
fn attach_wrap_setting(viewer: &ViewerWidget, window: &LcmdWindow) {
    viewer.set_wrap_lines(window.config_snapshot().viewer.wrap_lines);
    let weak = window.downgrade();
    viewer.set_wrap_handler(move |wrap| {
        if let Some(window) = weak.upgrade()
            && let Err(error) = window.save_config_setting("viewer.wrap_lines", &wrap)
        {
            window.show_setting_error(&error);
        }
    });
}

/// Starts the viewer with the configured syntax colouring
/// (`[viewer] highlight_syntax` and `highlight_limit_mib`).
/// Names the key of the Formatted view in the tooltip of its button.
fn attach_formatted_tooltip(viewer: &ViewerWidget, window: &LcmdWindow) {
    viewer.set_formatted_tooltip(&navigation::formatted_tooltip(window));
}

fn attach_highlight_setting(viewer: &ViewerWidget, window: &LcmdWindow) {
    let config = window.config_snapshot();
    viewer.set_unpack_limit(config.archives.max_preview_bytes);
    let viewer_config = config.viewer;
    viewer.set_syntax_highlighting(
        viewer_config.highlight_syntax,
        viewer_config.highlight_limit_bytes(),
    );
}

/// The syntax colouring preferences changed: follow them in the quick view
/// (a viewer that is open picks them up the next time a file opens).
pub fn apply_highlight_setting(window: &LcmdWindow) {
    if let Ok(slot) = window.quick_view_state().try_borrow()
        && let Some(view) = slot.as_ref()
    {
        for viewer in [
            view.current.as_ref(),
            view.pending.as_ref().map(|p| &p.content),
        ]
        .into_iter()
        .flatten()
        .filter_map(|content| content.viewer.as_ref())
        {
            attach_highlight_setting(viewer, window);
        }
    }
}

fn image_fit_wanted(window: &LcmdWindow) -> bool {
    window.config_snapshot().viewer.image_scale == lcmd_core::ViewerImageScale::Fit
}

/// Starts the viewer with the configured image scale (`[viewer] image_scale`).
fn attach_image_scale_setting(viewer: &ViewerWidget, window: &LcmdWindow) {
    viewer.set_image_fit(image_fit_wanted(window));
}

/// The `viewer.image_scale` preference changed: follow it in the quick view
/// (an open viewer keeps what the user chose there until the next file).
pub fn apply_image_scale_setting(window: &LcmdWindow) {
    let fit = image_fit_wanted(window);
    if let Ok(slot) = window.quick_view_state().try_borrow()
        && let Some(view) = slot.as_ref()
    {
        for viewer in [
            view.current.as_ref(),
            view.pending.as_ref().map(|p| &p.content),
        ]
        .into_iter()
        .flatten()
        .filter_map(|content| content.viewer.as_ref())
        {
            viewer.set_image_fit(fit);
        }
    }
}

/// The `viewer.wrap_lines` preference changed: follow it in the quick view.
pub fn apply_wrap_setting(window: &LcmdWindow) {
    let wrap = window.config_snapshot().viewer.wrap_lines;
    if let Ok(slot) = window.quick_view_state().try_borrow()
        && let Some(view) = slot.as_ref()
    {
        for viewer in [
            view.current.as_ref(),
            view.pending.as_ref().map(|p| &p.content),
        ]
        .into_iter()
        .flatten()
        .filter_map(|content| content.viewer.as_ref())
        {
            viewer.set_wrap_lines(wrap);
        }
    }
}

fn is_within(widget: &gtk::Widget, root: &impl IsA<gtk::Widget>) -> bool {
    widget == root.upcast_ref::<gtk::Widget>() || widget.is_ancestor(root)
}

/// Runs `then` once `location` can be read: at once, or after the password
/// of the encrypted archive that holds it has been asked for on the main
/// window. Nothing happens when the user cancels the question.
fn unlock_then(window: &LcmdWindow, location: &Location, then: impl FnOnce() + 'static) {
    let registry = window.registry();
    let Some(archive) = registry.archives().needs_password(location) else {
        then();
        return;
    };
    let check = crate::archives::archive_password::archive_check(&registry, &archive);
    let weak = window.downgrade();
    let unlocked = archive.clone();
    crate::archives::archive_password::ask(window, &archive, false, Some(check), move |password| {
        if let (Some(password), Some(window)) = (password, weak.upgrade()) {
            window
                .registry()
                .archives()
                .remember_password(&unlocked, password);
            then();
        }
    });
}

/// Opens the viewer on `opening`, in its own window or in the main window as
/// configured.
fn open_session(window: &LcmdWindow, opening: Opening) {
    // An encrypted member whose password is not known yet: ask first, on the
    // main window, then open the viewer.
    let weak = window.downgrade();
    unlock_then(window, &opening.current.clone(), move || {
        let Some(window) = weak.upgrade() else { return };
        if inline_requested(&window) {
            open_inline(&window, opening);
        } else {
            open_in_window(&window, opening);
        }
    });
}

struct FileSession {
    /// The file shown.
    current: Location,
    /// Whether the next or previous file keys moved the panel's cursor.
    stepped: bool,
    /// The panel it was opened from; none for a file opened on its own (a
    /// search result), which has no next or previous file.
    panel: Option<PanelFiles>,
    /// The viewer of the file shown (once a file of an archive or remote
    /// place has been read).
    viewer: Option<ViewerWidget>,
    /// A file of an archive or remote place that is being read: the widget
    /// that holds it and the token that stops the read.
    loading: Option<(gtk::Box, CancelToken)>,
    /// The mode the user had chosen in a file that was replaced while this
    /// one was still being read.
    kept_mode: Option<ViewerMode>,
    /// The buttons for the previous and next file in the shown viewer's toolbar.
    nav: Option<Rc<NavControls>>,
    /// The full-screen mode of the host that shows the session.
    full_screen: Option<Rc<FullScreen>>,
}

impl FileSession {
    fn new(opening: Opening) -> Self {
        Self {
            current: opening.current,
            stepped: false,
            panel: opening.panel,
            viewer: None,
            loading: None,
            kept_mode: None,
            nav: None,
            full_screen: None,
        }
    }

    fn is_full_screen(&self) -> bool {
        self.full_screen
            .as_ref()
            .is_some_and(|full_screen| full_screen.is_active())
    }

    /// What the viewer of the next file takes over from the one shown: the
    /// mode chosen by hand and, in full screen, the image to show until its
    /// own has arrived.
    fn carried_over(&mut self) -> (Option<ViewerMode>, Option<gtk::gdk::Paintable>) {
        let kept_mode = self
            .viewer
            .as_ref()
            .filter(|viewer| viewer.mode_chosen() && !viewer.shows_picture())
            .map(ViewerWidget::mode)
            // A plugin's view is by number, which is another file's.
            .filter(|mode| !matches!(mode, ViewerMode::Text | ViewerMode::Plugin(_)))
            .or_else(|| self.kept_mode.take());
        let held = self
            .is_full_screen()
            .then(|| self.viewer.as_ref().and_then(ViewerWidget::shown_image))
            .flatten();
        (kept_mode, held)
    }

    /// The file after or before the shown one, in the order of the panel.
    fn adjacent(&self, forward: bool) -> Option<Arc<Entry>> {
        let panel = self.panel.as_ref()?;
        let next = if self.is_full_screen() {
            // The slideshow steps from image to image.
            adjacent_matching(
                &panel.entries,
                &panel.marks,
                &self.current,
                forward,
                |entry| {
                    is_image_name(&entry.name)
                        || crate::plugins::viewers::viewers()
                            .picture_for_name(&entry.name.to_string_lossy())
                            .is_some()
                },
            )
        } else {
            adjacent_file(&panel.entries, &panel.marks, &self.current, forward)
        };
        next.cloned()
    }

    /// Releases the shown file: stops what loads and drops the widgets.
    fn close(&mut self) {
        self.viewer.take();
        if let Some((_, cancel)) = self.loading.take() {
            cancel.cancel();
        }
        self.nav.take();
        if let Some(full_screen) = self.full_screen.take() {
            full_screen.dispose();
        }
    }
}

thread_local! {
    /// The sessions of the viewers open in their own windows, so that a
    /// setting change can reach them (the sessions are owned by their windows).
    static WINDOW_SESSIONS: RefCell<Vec<std::rc::Weak<RefCell<FileSession>>>> =
        const { RefCell::new(Vec::new()) };
}

/// Shows the metadata of every viewer window again, e.g. after a change of
/// the size format.
fn refresh_window_viewers() {
    let sessions: Vec<_> = WINDOW_SESSIONS.with(|list| {
        let mut list = list.borrow_mut();
        list.retain(|session| session.strong_count() > 0);
        list.iter().filter_map(std::rc::Weak::upgrade).collect()
    });
    for session in sessions {
        if let Ok(session) = session.try_borrow()
            && let Some(viewer) = session.viewer.as_ref()
        {
            viewer.refresh_metadata();
        }
    }
}

/// Shows the session's current file in the host, in place of the one shown
/// before. A viewer in Hex, Metadata or Formatted mode that the user chose
/// keeps it (Formatted only where the new file can be reformatted); the
/// line wrapping and the image scale come from the settings, and the encoding
/// is detected again.
fn show_item(host: &Host, session: &Rc<RefCell<FileSession>>) {
    let Some(container) = host.container.upgrade() else {
        return;
    };
    let Ok(mut state) = session.try_borrow_mut() else {
        return;
    };
    let (kept_mode, held) = state.carried_over();
    if let Some(viewer) = state.viewer.take() {
        // A local file's viewer sits in the host, the viewer of a member in
        // its holder (removed below).
        if viewer.widget().parent().as_ref() == Some(container.upcast_ref()) {
            container.remove(viewer.widget());
        }
    }
    if let Some((holder, cancel)) = state.loading.take() {
        cancel.cancel();
        container.remove(&holder);
    }
    let Some(window) = host.window.upgrade() else {
        return;
    };
    let nav = state.panel.is_some().then(|| {
        let (host, session) = (host.clone(), Rc::downgrade(session));
        NavControls::new(&window, move |forward| {
            // After the click is handled: the button is replaced with the file.
            let (host, session) = (host.clone(), session.clone());
            glib::idle_add_local_once(move || {
                if let Some(session) = session.upgrade() {
                    step(&host, &session, forward);
                }
            });
        })
    });
    if let Some(nav) = &nav {
        nav.set_available(
            state.adjacent(false).is_some(),
            state.adjacent(true).is_some(),
        );
    }
    match state.current.clone() {
        Location::Local(path) => {
            let viewer = ViewerWidget::new(&path);
            attach_view_memory(&viewer, &window, ViewPlace::Viewer);
            attach_wrap_setting(&viewer, &window);
            attach_image_scale_setting(&viewer, &window);
            attach_highlight_setting(&viewer, &window);
            attach_formatted_tooltip(&viewer, &window);
            if let Some(mode) = kept_mode {
                viewer.set_preferred_mode(mode);
            }
            if let Some(nav) = &nav {
                viewer.prepend_to_toolbar(nav.widget());
            }
            let close = host.close.clone();
            viewer.set_close_handler(move || close());
            attach_full_screen(&viewer, &window, session);
            viewer.set_immersive(state.is_full_screen());
            if let Some(image) = &held {
                viewer.hold_image(image);
            }
            (host.set_title)(&path.display().to_string());
            container.append(viewer.widget());
            viewer.focus_content();
            state.viewer = Some(viewer);
        }
        location => {
            (host.set_title)(&title_path(&location));
            let known = state.panel.as_ref().and_then(|panel| {
                panel
                    .entries
                    .iter()
                    .find(|entry| entry.location == location)
                    .map(|entry| (**entry).clone())
            });
            let arrival = Arrival {
                host: host.clone(),
                session: Rc::downgrade(session),
                holder: gtk::Box::new(gtk::Orientation::Vertical, 0),
                placeholder: member_load::Placeholder::new(nav.as_deref(), host.close.clone()),
                nav: nav.clone(),
                kept_mode,
                location,
                known,
            };
            state.loading = Some(arrival.start(&window));
            state.kept_mode = kept_mode;
            // Nothing to focus until the file is read: keep the keys here.
            if state.is_full_screen() {
                container.grab_focus();
            }
            if !state.is_full_screen() {
                let focus = host.focus.clone();
                glib::idle_add_local_once(move || focus());
            }
        }
    }
    state.nav = nav;
}

/// The copy of a file of an archive or remote place, with what the viewer
/// needs to show it as that file.
fn member_source(
    window: &LcmdWindow,
    copy: SpooledFile,
    location: &Location,
    known: Option<&Entry>,
) -> MemberSource {
    MemberSource {
        copy,
        location: location.clone(),
        known: known.cloned(),
        vfs: window.registry().resolve(location),
    }
}

/// A file of an archive or remote place shown in a viewer window or page:
/// the "Loading…" line first, then its viewer.
#[derive(Clone)]
struct Arrival {
    host: Host,
    session: std::rc::Weak<RefCell<FileSession>>,
    /// What the host shows for the file: the placeholder, then the viewer.
    holder: gtk::Box,
    placeholder: member_load::Placeholder,
    nav: Option<Rc<NavControls>>,
    kept_mode: Option<ViewerMode>,
    location: Location,
    known: Option<Entry>,
}

impl Arrival {
    /// Puts the holder into the host and starts reading the file; returns
    /// the holder and the token that stops the read.
    fn start(self, window: &LcmdWindow) -> (gtk::Box, CancelToken) {
        self.holder.set_hexpand(true);
        self.holder.set_vexpand(true);
        self.holder.append(self.placeholder.widget());
        if let Some(container) = self.host.container.upgrade() {
            container.append(&self.holder);
        }
        let cancel = CancelToken::default();
        let holder = self.holder.clone();
        let callbacks = member_load::Callbacks {
            close: self.host.close.clone(),
            problem: Box::new(|| {}),
            done: Box::new({
                let arrival = self.clone();
                move |copy| arrival.loaded(copy)
            }),
        };
        member_load::load(
            window,
            self.location.clone(),
            &holder,
            &self.placeholder,
            cancel.clone(),
            callbacks,
        );
        (holder, cancel)
    }

    /// The file has been read: its viewer takes the place of the "Loading…"
    /// line.
    fn loaded(&self, copy: SpooledFile) {
        let (Some(window), Some(session)) = (self.host.window.upgrade(), self.session.upgrade())
        else {
            return;
        };
        let full_screen = session
            .try_borrow()
            .is_ok_and(|state| state.is_full_screen());
        let focus = full_screen || member_load::takes_focus(&window, &self.holder);
        let source = member_source(&window, copy, &self.location, self.known.as_ref());
        let viewer = ViewerWidget::member(source);
        attach_view_memory(&viewer, &window, ViewPlace::Viewer);
        attach_wrap_setting(&viewer, &window);
        attach_image_scale_setting(&viewer, &window);
        attach_highlight_setting(&viewer, &window);
        attach_formatted_tooltip(&viewer, &window);
        if let Some(mode) = self.kept_mode {
            viewer.set_preferred_mode(mode);
        }
        if let Some(nav) = &self.nav {
            self.placeholder.release(nav);
            viewer.prepend_to_toolbar(nav.widget());
        }
        let close = self.host.close.clone();
        viewer.set_close_handler(move || close());
        attach_full_screen(&viewer, &window, &session);
        viewer.set_immersive(full_screen);
        self.holder.remove(self.placeholder.widget());
        self.holder.append(viewer.widget());
        if focus {
            viewer.focus_content();
        }
        if let Ok(mut state) = session.try_borrow_mut() {
            state.kept_mode = None;
            state.viewer = Some(viewer);
        }
    }
}

/// Moves to the next or previous file of the panel (the keys and buttons):
/// shows it, puts the panel's cursor on it, or says that there is none.
fn step(host: &Host, session: &Rc<RefCell<FileSession>>, forward: bool) {
    let (next, nav) = {
        let Ok(state) = session.try_borrow() else {
            return;
        };
        (state.adjacent(forward), state.nav.clone())
    };
    let Some(entry) = next else {
        if let Some(nav) = nav {
            nav.say_no_file(forward);
        }
        return;
    };
    let Some(window) = host.window.upgrade() else {
        return;
    };
    let (host, session) = (host.clone(), session.clone());
    let location = entry.location.clone();
    // A member of an encrypted archive asks for its password first.
    unlock_then(&window, &location.clone(), move || {
        {
            let Ok(mut state) = session.try_borrow_mut() else {
                return;
            };
            state.current = location.clone();
            state.stepped = true;
            if let (Some(window), Some(panel)) = (host.window.upgrade(), &state.panel) {
                window.panel(panel.side).select_location(&location);
            }
        }
        show_item(&host, &session);
    });
}

/// Gives the viewer its "Full screen" button and menu item.
fn attach_full_screen(
    viewer: &ViewerWidget,
    window: &LcmdWindow,
    session: &Rc<RefCell<FileSession>>,
) {
    let session = Rc::downgrade(session);
    viewer.set_full_screen_handler(
        &navigation::full_screen_tooltip(window),
        navigation::full_screen_accel(window),
        move || {
            // After the click or menu is handled.
            let session = session.clone();
            glib::idle_add_local_once(move || {
                if let Some(session) = session.upgrade() {
                    toggle_full_screen(&session);
                }
            });
        },
    );
}

/// Full screen on or off for the image shown; false when the shown file is
/// not an image (the key is then left to others).
fn toggle_full_screen(session: &Rc<RefCell<FileSession>>) -> bool {
    let (full_screen, image) = {
        let Ok(state) = session.try_borrow() else {
            return false;
        };
        (
            state.full_screen.clone(),
            state
                .viewer
                .as_ref()
                .is_some_and(ViewerWidget::shows_picture),
        )
    };
    let Some(full_screen) = full_screen else {
        return false;
    };
    if full_screen.is_active() {
        full_screen.leave();
    } else if image {
        full_screen.enter();
    } else {
        return false;
    }
    true
}

/// Gives the session its full-screen mode: `window` is what goes full screen
/// (the viewer window, or the main window for the inline viewer).
fn attach_full_screen_mode(
    window: &gtk::Window,
    host: &Host,
    container: &gtk::Box,
    session: &Rc<RefCell<FileSession>>,
) {
    let weak = Rc::downgrade(session);
    let apply = move |on: bool| {
        let Some(session) = weak.upgrade() else {
            return;
        };
        // While the session is closing its viewer is already gone.
        let Ok(state) = session.try_borrow() else {
            return;
        };
        if let Some(viewer) = &state.viewer {
            viewer.set_immersive(on);
            viewer.focus_content();
        }
    };
    let full_screen = FullScreen::new(window, &host.window, container, apply);
    session.borrow_mut().full_screen = Some(full_screen);
}

/// The keys of the "Next file" and "Previous file" commands step through the
/// files of the panel the viewer was opened from, except while text is typed
/// (the find bar) or a popover is open.
fn attach_navigation(
    widget: &impl IsA<gtk::Widget>,
    window: &gtk::Window,
    host: &Host,
    session: &Rc<RefCell<FileSession>>,
) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak_window = window.downgrade();
    let host = host.clone();
    let session = session.clone();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let (Some(window), Some(main)) = (weak_window.upgrade(), host.window.upgrade()) else {
            return glib::Propagation::Proceed;
        };
        if gtk::prelude::GtkWindowExt::focus(&window).is_some_and(|focus| {
            focus.is::<gtk::Editable>() || focus.ancestor(gtk::Popover::static_type()).is_some()
        }) {
            return glib::Propagation::Proceed;
        }
        let full_screen = session
            .try_borrow()
            .is_ok_and(|session| session.is_full_screen());
        if full_screen {
            // Esc leaves full screen and keeps the viewer; the mode keys
            // would leave nothing but a text without its toolbar.
            if crate::window::inline_host::escape_key(key, modifiers) {
                toggle_full_screen(&session);
                return glib::Propagation::Stop;
            }
            if !modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK)
                && matches!(
                    key,
                    gtk::gdk::Key::_1
                        | gtk::gdk::Key::_2
                        | gtk::gdk::Key::_3
                        | gtk::gdk::Key::_4
                        | gtk::gdk::Key::_5
                        | gtk::gdk::Key::_6
                        | gtk::gdk::Key::_7
                )
            {
                return glib::Propagation::Stop;
            }
        }
        if navigation::is_full_screen_key(&main, key, modifiers) && toggle_full_screen(&session) {
            return glib::Propagation::Stop;
        }
        if navigation::is_toggle_formatted_key(&main, key, modifiers)
            && session.try_borrow().is_ok_and(|session| {
                session
                    .viewer
                    .as_ref()
                    .is_some_and(ViewerWidget::toggle_formatted)
            })
        {
            return glib::Propagation::Stop;
        }
        let Some(forward) = navigation::step_for_key(&main, key, modifiers) else {
            return glib::Propagation::Proceed;
        };
        if session
            .try_borrow()
            .is_ok_and(|session| session.panel.is_none())
        {
            return glib::Propagation::Proceed;
        }
        step(&host, &session, forward);
        glib::Propagation::Stop
    });
    widget.add_controller(keys);
}

fn open_in_window(window: &LcmdWindow, opening: Opening) {
    let viewer_window = gtk::Window::builder()
        .title(gettext("Viewer"))
        .transient_for(window)
        .default_width(900)
        .default_height(650)
        .build();
    let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
    viewer_window.set_child(Some(&container));
    let weak_window = viewer_window.downgrade();
    let title_window = weak_window.clone();
    let host = Host {
        window: window.downgrade(),
        container: container.downgrade(),
        set_title: Rc::new(move |path| {
            if let Some(window) = title_window.upgrade() {
                window.set_title(Some(
                    // Translators: window title of the viewer; {path} is the viewed file.
                    &gettext("Viewer — {path}").fill(&[("path", &path)]),
                ));
            }
        }),
        close: Rc::new(move || {
            if let Some(window) = weak_window.upgrade() {
                window.close();
            }
        }),
        // The window's own content takes the focus when it is shown.
        focus: Rc::new(|| {}),
    };
    let session = Rc::new(RefCell::new(FileSession::new(opening)));
    attach_full_screen_mode(&viewer_window, &host, &container, &session);
    show_item(&host, &session);
    WINDOW_SESSIONS.with(|list| list.borrow_mut().push(Rc::downgrade(&session)));
    attach_navigation(&viewer_window, viewer_window.upcast_ref(), &host, &session);
    let focus_back = remember_panel_focus(window);
    let weak = window.downgrade();
    viewer_window.connect_close_request(move |_| {
        let stepped = session.borrow().stepped;
        session.borrow_mut().close();
        focus_back();
        if stepped {
            // After the focus is back in the panel.
            frame_to_cursor(&weak);
        }
        glib::Propagation::Proceed
    });
    viewer_window.present();
}

// ---- Inline viewer: replaces the panels area of the main window. ----

/// State of the viewer shown inside the main window (a page of the in-window
/// host). Dropping it (or calling `clear_content`) cancels loading and
/// releases the viewed file.
pub struct InlineViewer {
    slot: gtk::Box,
    container: Option<gtk::Box>,
    session: Option<Rc<RefCell<FileSession>>>,
}

impl InlineViewer {
    fn clear_content(&mut self, slot: &gtk::Box) {
        if let Some(session) = self.session.take() {
            session.borrow_mut().close();
        }
        if let Some(container) = self.container.take() {
            slot.remove(&container);
        }
    }
}

pub fn inline_viewer_active(window: &LcmdWindow) -> bool {
    crate::window::inline_host::is_active(window, "viewer")
}

fn schedule_close(window: &LcmdWindow) {
    crate::window::inline_host::request_close(window, "viewer");
}

fn enter_inline(window: &LcmdWindow) -> InlineViewer {
    let slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let weak = window.downgrade();
    crate::window::inline_host::push(
        window,
        crate::window::inline_host::InlinePage {
            id: "viewer",
            name: n_!("Viewer"),
            title: crate::window::inline_host::PageTitle::simple(&gettext("Viewer")),
            content: slot.clone().upcast(),
            on_close: Rc::new(move || {
                let Some(window) = weak.upgrade() else { return };
                let view = window.inline_viewer_state().borrow_mut().take();
                if let Some(mut view) = view {
                    let stepped = view
                        .session
                        .as_ref()
                        .is_some_and(|session| session.borrow().stepped);
                    let slot = view.slot.clone();
                    view.clear_content(&slot);
                    if stepped {
                        frame_to_cursor(&window.downgrade());
                    }
                }
            }),
            confirm_close: None,
            on_focus: Some(focus_content(window)),
            default_widget: None,
            // Esc, F10 and Q close the viewer when the focus has been lost
            // or sits in the header bar.
            close_keys: crate::viewer::viewer_widget::is_close_key,
            escape_anywhere: false,
            alt_left_back: true,
        },
    );
    InlineViewer {
        slot,
        container: None,
        session: None,
    }
}

/// Puts the focus into the viewer content.
fn focus_content(window: &LcmdWindow) -> Rc<dyn Fn()> {
    let weak = window.downgrade();
    Rc::new(move || {
        let Some(window) = weak.upgrade() else { return };
        if let Some(slot) = crate::window::inline_host::content(&window, "viewer") {
            let focus = gtk::prelude::GtkWindowExt::focus(&window);
            if focus.is_none_or(|focus| !is_within(&focus, &slot)) {
                slot.child_focus(gtk::DirectionType::TabForward);
            }
        }
    })
}

fn open_inline(window: &LcmdWindow, opening: Opening) {
    // A second F3 (or a search-result view) reuses the open inline viewer.
    let existing = window.inline_viewer_state().borrow_mut().take();
    let mut view = existing.unwrap_or_else(|| enter_inline(window));
    let slot = view.slot.clone();
    view.clear_content(&slot);
    let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
    container.set_hexpand(true);
    container.set_vexpand(true);
    slot.append(&container);
    view.container = Some(container.clone());

    let weak = window.downgrade();
    let close: CloseFn = Rc::new(move || {
        if let Some(window) = weak.upgrade() {
            schedule_close(&window);
        }
    });
    let weak = window.downgrade();
    let set_title: Rc<dyn Fn(&str)> = Rc::new(move |text| {
        let name = std::path::Path::new(text).file_name().map_or_else(
            || text.to_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
        if let Some(window) = weak.upgrade() {
            crate::window::inline_host::set_title(
                &window,
                "viewer",
                &crate::window::inline_host::PageTitle {
                    label: name,
                    // Translators: window title of the viewer; {text} is the viewed file.
                    window: gettext("Viewer — {text}").fill(&[("text", &text)]),
                    tooltip: Some(text.to_owned()),
                },
            );
        }
    });
    let host = Host {
        window: window.downgrade(),
        container: container.downgrade(),
        set_title,
        close,
        focus: focus_content(window),
    };
    let session = Rc::new(RefCell::new(FileSession::new(opening)));
    attach_full_screen_mode(window.upcast_ref(), &host, &container, &session);
    show_item(&host, &session);
    attach_navigation(&container, window.upcast_ref(), &host, &session);
    view.session = Some(session);
    window.inline_viewer_state().replace(Some(view));
    let weak = window.downgrade();
    let focus = focus_content(window);
    glib::idle_add_local_once(move || {
        let Some(window) = weak.upgrade() else { return };
        if inline_viewer_active(&window) {
            focus();
        }
    });
}

/// Releases the files the inline viewer and Quick View of `window` hold, when
/// the window goes away: a process that ends does not drop its widgets, so the
/// temporary copy of a file of an archive would stay behind.
pub(crate) fn release_files(window: &LcmdWindow) {
    let view = window.inline_viewer_state().borrow_mut().take();
    if let Some(mut view) = view {
        let slot = view.slot.clone();
        view.clear_content(&slot);
    }
    // The pane itself stays: the session remembers that it was open.
    if let Some(view) = window.quick_view_state().borrow_mut().as_mut() {
        view.cancel_load();
    }
}

/// Close the inline viewer and return to the panels (or the search it was
/// opened from) with the focus where it was before the viewer opened.
pub fn close_inline(window: &LcmdWindow) {
    crate::window::inline_host::close(window, "viewer");
}

/// What the quick view shows: a widget in the stage and what keeps it alive.
struct Content {
    widget: gtk::Widget,
    viewer: Option<ViewerWidget>,
    folder: Option<crate::viewer::metadata_view::MetadataView>,
    /// Stops the worker that reads a member of an archive or disk image.
    stream: Option<CancelToken>,
}

impl Content {
    /// Stops what still loads for this content.
    fn cancel(&self) {
        if let Some(folder) = &self.folder {
            folder.cancel();
        }
        if let Some(stream) = &self.stream {
            stream.cancel();
        }
    }
}

/// A preview that is being loaded off-screen (transparent, in the stage).
struct Pending {
    content: Content,
    generation: u64,
    /// Shows the preview anyway after `READY_LIMIT`.
    limit: Option<glib::SourceId>,
}

/// The quick view pane. Its content changes without an empty or half-built
/// state in between: the next preview is built next to the current one
/// (transparent and out of the layout), and replaces it in one step when it
/// has something to show. The pane size never depends on the content.
pub struct QuickView {
    side: Side,
    follow_active: bool,
    container: gtk::Box,
    /// An overlay over an empty child: the previews are laid over it, so
    /// their size requests do not reach the pane.
    stage: gtk::Overlay,
    spinner: libadwaita::Spinner,
    /// The file name in the header: that of the shown preview.
    name: gtk::Label,
    /// The name of the item being loaded, for the header once it shows.
    next_name: String,
    key: Option<(Side, Option<EntryKey>)>,
    timer: Option<glib::SourceId>,
    spinner_timer: Option<glib::SourceId>,
    generation: u64,
    current: Option<Content>,
    pending: Option<Pending>,
}

impl QuickView {
    fn new(window: &LcmdWindow, side: Side, follow_active: bool) -> Self {
        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        container.set_hexpand(true);
        container.set_vexpand(true);
        let spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        spacer.set_hexpand(true);
        spacer.set_vexpand(true);
        let stage = gtk::Overlay::new();
        stage.set_child(Some(&spacer));
        stage.set_hexpand(true);
        stage.set_vexpand(true);
        stage.set_overflow(gtk::Overflow::Hidden);
        let spinner = libadwaita::Spinner::new();
        spinner.set_size_request(16, 16);
        spinner.set_halign(gtk::Align::End);
        spinner.set_valign(gtk::Align::Start);
        spinner.set_margin_top(8);
        spinner.set_margin_end(8);
        spinner.set_can_target(false);
        spinner.set_visible(false);
        spinner.set_tooltip_text(Some(&gettext("Loading preview…")));
        stage.add_overlay(&spinner);
        let name = gtk::Label::new(None);
        container.append(&preview_header(window, &name));
        container.append(&stage);
        Self {
            side,
            follow_active,
            container,
            stage,
            spinner,
            name,
            next_name: String::new(),
            key: None,
            timer: None,
            spinner_timer: None,
            generation: 0,
            current: None,
            pending: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn container_widget(&self) -> gtk::Widget {
        self.container.clone().upcast()
    }

    fn stop_spinner(&mut self) {
        if let Some(timer) = self.spinner_timer.take() {
            timer.remove();
        }
        self.spinner.set_visible(false);
    }

    /// Drops the load in progress (the shown preview stays).
    fn cancel_pending(&mut self) {
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
        if let Some(pending) = self.pending.take() {
            if let Some(limit) = pending.limit {
                limit.remove();
            }
            self.stage.remove_overlay(&pending.content.widget);
            pending.content.cancel();
        }
    }

    /// Puts `content` on the stage (if it is not there yet), in place of the
    /// shown one, within one frame. Returns whether the focus was in the old
    /// preview and moved to the new one.
    fn show(&mut self, content: Content, window: &LcmdWindow) {
        self.stop_spinner();
        self.name.set_text(&self.next_name);
        self.name.set_tooltip_text(Some(&self.next_name));
        let focused = self.current.as_ref().is_some_and(|old| {
            gtk::prelude::GtkWindowExt::focus(window).is_some_and(|f| is_within(&f, &old.widget))
        });
        if content.widget.parent().is_none() {
            self.stage.add_overlay(&content.widget);
        }
        content.widget.set_opacity(1.0);
        content.widget.set_can_target(true);
        content.widget.set_can_focus(true);
        if let Some(old) = self.current.replace(content) {
            old.cancel();
            self.stage.remove_overlay(&old.widget);
        }
        if focused && let Some(now) = &self.current {
            now.widget.child_focus(gtk::DirectionType::TabForward);
        }
    }

    fn cancel_load(&mut self) {
        self.cancel_pending();
        self.stop_spinner();
        if let Some(old) = self.current.take() {
            old.cancel();
            self.stage.remove_overlay(&old.widget);
        }
    }
}

impl Drop for QuickView {
    fn drop(&mut self) {
        self.cancel_load();
    }
}

fn opposite(side: Side) -> Side {
    match side {
        Side::Left => Side::Right,
        Side::Right => Side::Left,
    }
}

fn set_pane(window: &LcmdWindow, side: Side, child: &impl IsA<gtk::Widget>) {
    match side {
        Side::Left => window.panels().set_start_child(Some(child)),
        Side::Right => window.panels().set_end_child(Some(child)),
    }
}

/// The slim line above the preview: what the pane is, the file it shows and a
/// button that closes it.
fn preview_header(window: &LcmdWindow, name: &gtk::Label) -> gtk::Box {
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    header.add_css_class("quick-view-header");
    let title = gtk::Label::new(Some(&gettext("Quick view")));
    title.add_css_class("heading");
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    name.add_css_class("dim-label");
    name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    name.set_hexpand(true);
    name.set_xalign(0.0);
    let close = gtk::Button::from_icon_name("window-close-symbolic");
    close.add_css_class("flat");
    close.set_focus_on_click(false);
    let label = gettext("Close Quick view");
    crate::a11y::label(&close, &label);
    let bindings = lcmd_app::command_surfaces::effective_accels(&window.keymap_bindings());
    let tooltip = bindings
        .get("panel.quick-view")
        .and_then(|accels| accels.first())
        .and_then(|accel| gtk::accelerator_parse(accel.as_str()))
        .map_or(label, |(key, modifiers)| {
            // Translators: tooltip of a button; {shortcut} is its keyboard shortcut, such as "Ctrl+Q".
            gettext("Close Quick view ({shortcut})")
                .fill(&[("shortcut", &gtk::accelerator_get_label(key, modifiers))])
        });
    close.set_tooltip_text(Some(&tooltip));
    let weak = window.downgrade();
    close.connect_clicked(move |_| {
        if let Some(window) = weak.upgrade()
            && let Some(side) = quick_view_side(&window)
        {
            toggle_panel_quick_view(&window, side);
        }
    });
    header.append(&title);
    header.append(name);
    header.append(&close);
    header
}

pub fn toggle_quick_view(window: &LcmdWindow) {
    toggle_preview(window, opposite(window.active()), true);
}

pub fn quick_view_side(window: &LcmdWindow) -> Option<Side> {
    window
        .quick_view_state()
        .borrow()
        .as_ref()
        .map(|view| view.side)
}

pub fn toggle_panel_quick_view(window: &LcmdWindow, side: Side) {
    toggle_preview(window, side, false);
}

fn toggle_preview(window: &LcmdWindow, side: Side, follow_active: bool) {
    let had_focus = quick_view_has_focus(window);
    let previous = window.quick_view_state().borrow_mut().take();
    if let Some(view) = previous {
        let close = follow_active || view.side == side;
        set_pane(window, view.side, window.panel(view.side));
        drop(view);
        window.layout().set_preview(false);
        window.ensure_active_panel_visible();
        if had_focus {
            // The focused preview is gone: the keyboard goes back to the list.
            leave_quick_view(window);
        }
        if close {
            window.refresh_panel_actions();
            return;
        }
    }
    let view = QuickView::new(window, side, follow_active);
    set_pane(window, side, &view.container);
    window.quick_view_state().replace(Some(view));
    window.layout().set_preview(true);
    update_quick_view(window);
    window.refresh_panel_actions();
}

pub fn update_quick_view(window: &LcmdWindow) {
    let mut slot = window.quick_view_state().borrow_mut();
    let Some(view) = slot.as_mut() else { return };
    let source = if view.follow_active {
        window.active()
    } else {
        opposite(view.side)
    };
    let entry = window.panel(source).selected_entry();
    let key = (source, entry.as_ref().map(|entry| entry.key()));
    let target = opposite(source);
    if view.side != target {
        set_pane(window, view.side, window.panel(view.side));
        set_pane(window, target, &view.container);
        view.side = target;
        window.layout().set_preview(true);
    }
    if view.key.as_ref() == Some(&key) {
        return;
    }
    view.key = Some(key);
    view.cancel_pending();
    view.generation = view.generation.wrapping_add(1);
    if view.current.is_some() && view.spinner_timer.is_none() && !view.spinner.is_visible() {
        let weak = window.downgrade();
        view.spinner_timer = Some(glib::timeout_add_local_once(SPINNER_DELAY, move || {
            let Some(window) = weak.upgrade() else { return };
            let Ok(mut slot) = window.quick_view_state().try_borrow_mut() else {
                return;
            };
            if let Some(view) = slot.as_mut() {
                view.spinner_timer = None;
                view.spinner.set_visible(true);
            }
        }));
    }
    let weak = window.downgrade();
    view.timer = Some(glib::timeout_add_local_once(DEBOUNCE, move || {
        let Some(window) = weak.upgrade() else { return };
        let mut slot = window.quick_view_state().borrow_mut();
        let Some(view) = slot.as_mut() else { return };
        view.timer = None;
        load_preview(&window, view, entry);
    }));
}

/// Shows the quick view's item again, e.g. after a change of the size
/// format.
pub fn refresh_quick_view(window: &LcmdWindow) {
    refresh_window_viewers();
    // An inline viewer in Metadata mode shows the new format too.
    if let Ok(slot) = window.inline_viewer_state().try_borrow()
        && let Some(session) = slot.as_ref().and_then(|view| view.session.as_ref())
        && let Ok(session) = session.try_borrow()
        && let Some(viewer) = session.viewer.as_ref()
    {
        viewer.refresh_metadata();
    }
    if let Some(view) = window.quick_view_state().borrow_mut().as_mut() {
        view.key = None;
    }
    update_quick_view(window);
}

pub fn quick_view_has_focus(window: &LcmdWindow) -> bool {
    let slot = window.quick_view_state().borrow();
    let Some(view) = slot.as_ref() else {
        return false;
    };
    gtk::prelude::GtkWindowExt::focus(window)
        .is_some_and(|focus| focus == view.container || focus.is_ancestor(&view.container))
}

/// Removes the selection of the whole text in the Quick View (Escape).
pub fn clear_quick_view_selection(window: &LcmdWindow) {
    let Ok(slot) = window.quick_view_state().try_borrow() else {
        return;
    };
    if let Some(viewer) = slot
        .as_ref()
        .and_then(|view| view.current.as_ref())
        .and_then(|content| content.viewer.as_ref())
    {
        viewer.clear_selection();
    }
}

/// The key of "Toggle formatted view" in the Quick View: switches the preview
/// of a JSON, JSONC or XML file between the formatted and the raw text.
/// Returns whether the key was handled.
pub fn toggle_formatted_quick_view(
    window: &LcmdWindow,
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> bool {
    if !navigation::is_toggle_formatted_key(window, key, modifiers) {
        return false;
    }
    let Ok(slot) = window.quick_view_state().try_borrow() else {
        return false;
    };
    slot.as_ref()
        .and_then(|view| view.current.as_ref())
        .and_then(|content| content.viewer.as_ref())
        .is_some_and(ViewerWidget::toggle_formatted)
}

/// The "Next file" and "Previous file" keys in the Quick View: moves the
/// cursor of the panel it follows to the next or previous file (folders are
/// skipped, and only marked files are visited when any are marked); the
/// preview follows the cursor. Returns whether the key was one of them, so
/// that it is not handled twice.
pub fn step_quick_view(
    window: &LcmdWindow,
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> bool {
    let source = {
        let Ok(slot) = window.quick_view_state().try_borrow() else {
            return false;
        };
        let Some(view) = slot.as_ref() else {
            return false;
        };
        if view.follow_active {
            window.active()
        } else {
            opposite(view.side)
        }
    };
    let Some(forward) = navigation::step_for_key(window, key, modifiers) else {
        return false;
    };
    let panel = window.panel(source);
    let Some(current) = panel.selected_entry() else {
        return true;
    };
    let entries = panel.entries();
    if let Some(next) = adjacent_file(
        &entries,
        &window.marks_of(source),
        &current.location,
        forward,
    ) {
        panel.select_location(&next.location);
    } else {
        window.notify(
            crate::window::notice::Notice::new(if forward {
                gettext("This is the last file")
            } else {
                gettext("This is the first file")
            })
            .replacing("viewer-no-file"),
        );
    }
    true
}

/// Moves the keyboard focus into the shown Quick View (Tab from a panel), so
/// the arrow keys, Page Up/Down, Home/End and the viewer's own keys act on the
/// preview. The active panel and the side of the Quick View do not change.
/// Returns whether the preview has the focus afterwards; it has nothing to
/// focus while it only shows a message or is still loading its first content.
pub fn focus_quick_view(window: &LcmdWindow) -> bool {
    {
        let Ok(slot) = window.quick_view_state().try_borrow() else {
            return false;
        };
        let Some(content) = slot.as_ref().and_then(|view| view.current.as_ref()) else {
            return false;
        };
        if let Some(viewer) = &content.viewer {
            viewer.focus_content();
        } else if let Some(target) = focus_target(&content.widget) {
            target.grab_focus();
        }
    }
    quick_view_has_focus(window)
}

/// Gives the keyboard focus back to the list of the active panel, on its
/// cursor row.
pub fn leave_quick_view(window: &LcmdWindow) {
    window.focus_active_panel();
    window.panel(window.active()).focus_cursor_row();
}

/// The first shown widget of a preview that takes the focus and is not one of
/// the mode buttons of its toolbar: the text, the image or the metadata list.
fn focus_target(root: &gtk::Widget) -> Option<gtk::Widget> {
    let mut pending = vec![root.clone()];
    while let Some(widget) = pending.pop() {
        if !widget.is_mapped() {
            continue;
        }
        if widget != *root
            && widget.is_focusable()
            && widget.can_target()
            && !widget.is::<gtk::Button>()
            && !widget.is::<gtk::ToggleButton>()
        {
            return Some(widget);
        }
        let mut children = Vec::new();
        let mut child = widget.first_child();
        while let Some(current) = child {
            child = current.next_sibling();
            children.push(current);
        }
        pending.extend(children.into_iter().rev());
    }
    None
}

/// A line of text, shown at once.
fn message(text: &str) -> Content {
    let label = gtk::Label::new(Some(text));
    label.set_wrap(true);
    label.set_margin_top(12);
    label.set_valign(gtk::Align::Start);
    Content {
        widget: label.upcast(),
        viewer: None,
        folder: None,
        stream: None,
    }
}

/// Shows the pending preview (as far as it got) in place of the current one.
fn finish_pending(window: &LcmdWindow, generation: u64) {
    let Ok(mut slot) = window.quick_view_state().try_borrow_mut() else {
        return;
    };
    let Some(view) = slot.as_mut() else { return };
    if view
        .pending
        .as_ref()
        .is_none_or(|p| p.generation != generation)
    {
        return;
    }
    if let Some(pending) = view.pending.take() {
        if let Some(limit) = pending.limit {
            limit.remove();
        }
        view.show(pending.content, window);
    }
}

fn load_preview(window: &LcmdWindow, view: &mut QuickView, entry: Option<Arc<Entry>>) {
    view.next_name = entry.as_ref().map_or_else(String::new, |entry| {
        lcmd_core::shown_name(&entry.name.to_string_lossy()).into_owned()
    });
    let Some(entry) = entry else {
        view.show(message(&gettext("No file selected")), window);
        return;
    };
    if let Some(text) = crate::archives::archive_open::refusal(&entry) {
        view.show(message(&text), window);
    } else if entry.is_dir_like() {
        let metadata = crate::viewer::metadata_view::MetadataView::new();
        // Through the VFS that holds the folder (an archive or disk image
        // backend, not the local one).
        metadata.show_folder(&entry, window.registry().resolve(&entry.location));
        view.show(
            Content {
                widget: metadata.widget().clone().upcast(),
                viewer: None,
                folder: Some(metadata),
                stream: None,
            },
            window,
        );
    } else if let Some(path) = local_file(&entry) {
        let viewer = ViewerWidget::preview(path);
        attach_view_memory(&viewer, window, ViewPlace::QuickView);
        attach_wrap_setting(&viewer, window);
        attach_image_scale_setting(&viewer, window);
        attach_highlight_setting(&viewer, window);
        attach_formatted_tooltip(&viewer, window);
        let widget: gtk::Widget = viewer.widget().clone().upcast();
        // Built in place but invisible until it has something to show.
        widget.set_opacity(0.0);
        widget.set_can_target(false);
        // Nor reachable with Tab while it is invisible.
        widget.set_can_focus(false);
        view.stage.add_overlay(&widget);
        let generation = view.generation;
        let weak = window.downgrade();
        viewer.set_ready_handler({
            let weak = weak.clone();
            move || {
                if let Some(window) = weak.upgrade() {
                    finish_pending(&window, generation);
                }
            }
        });
        let limit = glib::timeout_add_local_once(READY_LIMIT, move || {
            let Some(window) = weak.upgrade() else { return };
            // The source is gone once it has run: forget it first.
            if let Ok(mut slot) = window.quick_view_state().try_borrow_mut()
                && let Some(pending) = slot
                    .as_mut()
                    .and_then(|view| view.pending.as_mut())
                    .filter(|pending| pending.generation == generation)
            {
                pending.limit = None;
            }
            finish_pending(&window, generation);
        });
        view.pending = Some(Pending {
            content: Content {
                widget,
                viewer: Some(viewer),
                folder: None,
                stream: None,
            },
            generation,
            limit: Some(limit),
        });
    } else if let Some(location) = vfs_file(&entry) {
        load_member_preview(window, view, location, &entry);
    } else {
        view.show(
            message(&gettext("Preview is available for local files only")),
            window,
        );
    }
}

/// The Quick View of a file of an archive, disk image or remote place: read
/// through the VFS into a temporary copy (as F3 does), then shown by the same
/// viewer as a local file, built next to the current preview as for one.
fn load_member_preview(
    window: &LcmdWindow,
    view: &mut QuickView,
    location: Location,
    entry: &Arc<Entry>,
) {
    let holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
    holder.set_hexpand(true);
    holder.set_vexpand(true);
    let placeholder = member_load::Placeholder::new(None, Rc::new(|| {}));
    holder.append(placeholder.widget());
    let widget: gtk::Widget = holder.clone().upcast();
    // Built in place but invisible until it has something to show.
    widget.set_opacity(0.0);
    widget.set_can_target(false);
    widget.set_can_focus(false);
    view.stage.add_overlay(&widget);
    let generation = view.generation;
    let weak = window.downgrade();
    let limit = glib::timeout_add_local_once(READY_LIMIT, {
        let weak = weak.clone();
        move || {
            let Some(window) = weak.upgrade() else { return };
            // The source is gone once it has run: forget it first.
            if let Ok(mut slot) = window.quick_view_state().try_borrow_mut()
                && let Some(pending) = slot
                    .as_mut()
                    .and_then(|view| view.pending.as_mut())
                    .filter(|pending| pending.generation == generation)
            {
                pending.limit = None;
            }
            finish_pending(&window, generation);
        }
    });
    let cancel = CancelToken::default();
    view.pending = Some(Pending {
        content: Content {
            widget,
            viewer: None,
            folder: None,
            stream: Some(cancel.clone()),
        },
        generation,
        limit: Some(limit),
    });
    let known = (**entry).clone();
    member_load::load(
        window,
        location.clone(),
        &holder,
        &placeholder,
        cancel,
        member_load::Callbacks {
            close: Rc::new(|| {}),
            // A question or an error is shown at once, not after the limit.
            problem: Box::new({
                let weak = weak.clone();
                move || {
                    if let Some(window) = weak.upgrade() {
                        finish_pending(&window, generation);
                    }
                }
            }),
            done: Box::new({
                let (holder, placeholder) = (holder.clone(), placeholder.clone());
                move |copy| {
                    let Some(window) = weak.upgrade() else { return };
                    let viewer = ViewerWidget::member_preview(member_source(
                        &window,
                        copy,
                        &location,
                        Some(&known),
                    ));
                    attach_view_memory(&viewer, &window, ViewPlace::QuickView);
                    attach_wrap_setting(&viewer, &window);
                    attach_image_scale_setting(&viewer, &window);
                    attach_highlight_setting(&viewer, &window);
                    attach_formatted_tooltip(&viewer, &window);
                    viewer.set_ready_handler({
                        let weak = window.downgrade();
                        move || {
                            if let Some(window) = weak.upgrade() {
                                finish_pending(&window, generation);
                            }
                        }
                    });
                    holder.remove(placeholder.widget());
                    holder.append(viewer.widget());
                    // The preview that is still current or pending keeps the viewer.
                    let Ok(mut slot) = window.quick_view_state().try_borrow_mut() else {
                        return;
                    };
                    let widget: &gtk::Widget = holder.upcast_ref();
                    if let Some(content) = slot.as_mut().and_then(|view| {
                        view.pending
                            .as_mut()
                            .map(|pending| &mut pending.content)
                            .into_iter()
                            .chain(view.current.as_mut())
                            .find(|content| content.widget == *widget)
                    }) {
                        content.viewer = Some(viewer);
                    }
                }
            }),
        },
    );
}

/// A location as the viewer's title shows it: a plugin's place by its name, a
/// server's address with the names as they read, not percent-encoded.
fn title_path(location: &Location) -> String {
    match location {
        // The name of a plugin's place is decoded already.
        Location::Remote { uri } => crate::plugins::places::shown(uri).unwrap_or_else(|| {
            lcmd_core::location::percent_decode(&crate::network::ssh_alias::shown(uri))
        }),
        other => crate::network::ssh_alias::shown_location(other),
    }
}

#[cfg(test)]
mod title_tests {
    use super::*;

    #[test]
    fn viewer_title_shows_remote_names_decoded() {
        let location = Location::Remote {
            uri: "sftp://host/In%20box/Za%C5%BC%C3%B3%C5%82%C4%87%202.eml".to_owned(),
        };
        assert_eq!(title_path(&location), "sftp://host/In box/Zażółć 2.eml");
        let local = Location::Local("/tmp/100%25.txt".into());
        assert_eq!(title_path(&local), "/tmp/100%25.txt");
    }
}
