//! The one path every message to the user goes through.
//!
//! A [`Notice`] is shown by [`LcmdWindow::notify`] either as a toast in the
//! window or, with `general.notifications = "system"`, as a desktop
//! notification (`gio::Notification`, which `GLib` delivers through the
//! `FreeDesktop` notification service or, in a sandbox, the portal).
//!
//! Which notices may leave the window ([`Placement`]):
//!
//! * [`Placement::Anywhere`]: results that can arrive while the user looks at
//!   something else: job summaries, finished shell commands, errors of
//!   background work (disk usage scan, refreshing search results).
//! * [`Placement::InWindow`] (the default): immediate feedback to something
//!   the user just did in the window: why a command is unavailable, a failed
//!   rename or setting, "Created file", unsupported paste. A notification
//!   centre entry for these would only be noise, so they stay toasts in
//!   every mode.
//!
//! When the system route is chosen but unavailable (no D-Bus session, no
//! notification service, Windows), the notice is shown as a toast: a message
//! is never dropped. [`route`] is the pure decision, tested without a desktop.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use lcmd_core::NotificationMode;
use libadwaita as adw;
use libadwaita::prelude::{AdwApplicationWindowExt as _, AdwDialogExt as _};

use crate::dialogs::question_dialog::QuestionDialog;
use crate::i18n::gettext;
use crate::window::LcmdWindow;

/// What clicking a notice's button (or a system notification) does.
pub(crate) type NoticeCallback = Rc<dyn Fn(&LcmdWindow)>;

/// Application action behind system notifications: target `(window id, token)`.
/// Token 0 only brings the window to the front.
pub(crate) const NOTICE_ACTION: &str = "notice";

/// How many system-notification callbacks a window keeps; the oldest go first.
const KEPT_CALLBACKS: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Priority {
    Normal,
    /// Errors; also replaces a lingering toast.
    High,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Placement {
    /// Feedback about what the user just did in the window: always a toast.
    InWindow,
    /// May be a system notification when the user chose them.
    Anywhere,
}

/// The id of the message after a rename: a new one also replaces the toast of
/// the one before, shown or still waiting.
pub(crate) const RENAMED_NOTICE: &str = "renamed";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    Toast,
    System,
}

/// The routing decision: system notifications only for notices that may leave
/// the window, when the user chose them and the desktop can show them.
pub(crate) fn route(mode: NotificationMode, placement: Placement, available: bool) -> Route {
    if mode == NotificationMode::System && placement == Placement::Anywhere && available {
        Route::System
    } else {
        Route::Toast
    }
}

/// A button on the notice.
#[derive(Clone)]
pub(crate) struct NoticeAction {
    pub label: String,
    pub run: NoticeCallback,
    /// What it does is seen in the panels: pages and dialogs over them are
    /// closed first.
    pub in_panels: bool,
}

/// A toast with something to click, or that stays until it is closed, shown
/// over a page or a dialog: shown again if that goes away before the toast.
pub struct CoveredToast {
    surface: glib::WeakRef<adw::ToastOverlay>,
    notice: Notice,
    dismissed: Rc<Cell<bool>>,
}

#[derive(Clone)]
pub(crate) struct Notice {
    pub text: String,
    /// Title of a system notification (default "lcmd").
    pub title: Option<String>,
    pub priority: Priority,
    pub placement: Placement,
    /// A later notice with the same id replaces this one in the notification
    /// centre (toasts are replaced by priority, and for [`RENAMED_NOTICE`]).
    pub id: Option<String>,
    /// Toast timeout in seconds (None: the libadwaita default).
    pub timeout: Option<u32>,
    pub action: Option<NoticeAction>,
    /// A toast that stays must not hold up what comes after it: later toasts
    /// go in front of it.
    pub yields: bool,
}

impl Notice {
    /// An in-window notice with normal priority.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            title: None,
            priority: Priority::Normal,
            placement: Placement::InWindow,
            id: None,
            timeout: None,
            action: None,
            yields: false,
        }
    }

    /// Later toasts do not wait until this one is closed.
    pub fn yielding(mut self) -> Self {
        self.yields = true;
        self
    }

    pub fn high(mut self) -> Self {
        self.priority = Priority::High;
        self
    }

    pub fn anywhere(mut self) -> Self {
        self.placement = Placement::Anywhere;
        self
    }

    pub fn replacing(mut self, id: &str) -> Self {
        self.id = Some(id.to_owned());
        self
    }

    pub fn timeout(mut self, seconds: u32) -> Self {
        self.timeout = Some(seconds);
        self
    }

    pub fn action(mut self, label: impl Into<String>, run: impl Fn(&LcmdWindow) + 'static) -> Self {
        self.action = Some(NoticeAction {
            label: label.into(),
            run: Rc::new(run),
            in_panels: false,
        });
        self
    }

    /// The button shows something in the panels.
    pub fn reveals_panels(mut self) -> Self {
        if let Some(action) = &mut self.action {
            action.in_panels = true;
        }
        self
    }
}

/// Callbacks of the buttons of sent system notifications.
#[derive(Default)]
pub struct PendingActions {
    next: u32,
    callbacks: BTreeMap<u32, NoticeCallback>,
}

impl PendingActions {
    fn store(&mut self, callback: NoticeCallback) -> u32 {
        self.next = self.next.wrapping_add(1).max(1);
        self.callbacks.insert(self.next, callback);
        while self.callbacks.len() > KEPT_CALLBACKS {
            self.callbacks.pop_first();
        }
        self.next
    }

    pub fn take(&mut self, token: u32) -> Option<NoticeCallback> {
        self.callbacks.remove(&token)
    }
}

/// The most characters of a line of a toast, and the fewest.
const TOAST_LINE: (i32, i32) = (60, 16);
/// Roughly what the button, the close button and the margins of a toast take,
/// and the width of a character.
const TOAST_REST: i32 = 200;
const TOAST_CHAR: i32 = 10;

/// The characters of a line of a toast shown in `width` pixels (0: unknown).
fn toast_line(width: i32) -> i32 {
    let (most, fewest) = TOAST_LINE;
    if width <= 0 {
        return most;
    }
    ((width - TOAST_REST) / TOAST_CHAR).clamp(fewest, most)
}

/// A toast cuts a long title short: a text too long for one line in `width`
/// pixels is wrapped to as many lines as it needs.
pub(crate) fn wrap_title(toast: &adw::Toast, text: &str, width: i32) {
    let fits = usize::try_from(toast_line(width)).is_ok_and(|line| text.chars().count() <= line);
    if fits && !text.contains('\n') {
        return;
    }
    let label = gtk::Label::new(Some(text));
    label.add_css_class("heading");
    label.set_wrap(true);
    // File names have no spaces to break at.
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_xalign(0.0);
    label.set_max_width_chars(toast_line(width));
    // A hyphen added at a break would read as part of a file name.
    let attributes = gtk::pango::AttrList::new();
    attributes.insert(gtk::pango::AttrInt::new_insert_hyphens(false));
    label.set_attributes(Some(&attributes));
    let weak = toast.downgrade();
    label.connect_map(move |label| {
        // A toast announces its title, not a label in its place: it only says
        // that it appeared.
        let high = weak
            .upgrade()
            .is_some_and(|toast| toast.priority() == adw::ToastPriority::High);
        let priority = if high {
            gtk::AccessibleAnnouncementPriority::High
        } else {
            gtk::AccessibleAnnouncementPriority::Medium
        };
        crate::a11y::announce_with_priority(label, &label.text(), priority);
        // The round ends of a toast would cut off the corners of the text.
        let toast = std::iter::successors(label.parent(), WidgetExt::parent)
            .find(|widget| widget.css_name() == "toast");
        if let Some(toast) = toast {
            toast.add_css_class("wrapped");
        }
    });
    toast.set_custom_title(Some(&label));
}

/// What a system notification would carry (recorded instead of sent in tests).
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SentNotification {
    pub id: Option<String>,
    pub title: String,
    pub body: String,
    pub button: Option<String>,
    pub high: bool,
}

/// Registers `app.notice` once per application.
pub(crate) fn install_app_action(application: &adw::Application) {
    if application.lookup_action(NOTICE_ACTION).is_some() {
        return;
    }
    let action = gio::SimpleAction::new(
        NOTICE_ACTION,
        Some(glib::VariantTy::new("(uu)").expect("valid variant type")),
    );
    let weak = application.downgrade();
    action.connect_activate(move |_, parameter| {
        let Some((window_id, token)) = parameter.and_then(glib::Variant::get::<(u32, u32)>) else {
            return;
        };
        let Some(application) = weak.upgrade() else {
            return;
        };
        // The window that showed the notice, or else a main window.
        let window = application
            .window_by_id(window_id)
            .and_downcast::<LcmdWindow>()
            .or_else(|| crate::application::main_window(&application));
        if let Some(window) = window {
            window.run_notice_action(token);
        }
    });
    application.add_action(&action);
}

/// Whether the desktop can show system notifications, kept current without
/// blocking: while the mode is "system" the notification service's bus name
/// is watched (the portal's in a Flatpak sandbox) and, once, the list of
/// activatable names is asked for; both answers arrive asynchronously. Until
/// the first answer the service counts as missing, so notices are toasts.
/// Windows has no `GLib` notification backend: never available there.
#[derive(Default)]
pub struct SystemWatch {
    state: Rc<WatchState>,
    watcher: RefCell<Option<gio::WatcherId>>,
}

#[derive(Default)]
struct WatchState {
    owned: Cell<bool>,
    activatable: Cell<bool>,
    /// Bumped on every start and stop, so late answers of a stopped watch are ignored.
    generation: Cell<u32>,
}

impl SystemWatch {
    /// The cached answer.
    fn available(&self) -> bool {
        self.state.owned.get() || self.state.activatable.get()
    }

    #[cfg(unix)]
    fn start(&self, application: &gio::Application) {
        if self.watcher.borrow().is_some() {
            return;
        }
        let Some(connection) = application.dbus_connection() else {
            return;
        };
        let name = if std::path::Path::new("/.flatpak-info").exists() {
            "org.freedesktop.portal.Desktop"
        } else {
            "org.freedesktop.Notifications"
        };
        let generation = self.state.generation.get().wrapping_add(1);
        self.state.generation.set(generation);
        let appeared = self.state.clone();
        let vanished = self.state.clone();
        let id = gio::bus_watch_name_on_connection(
            &connection,
            name,
            gio::BusNameWatcherFlags::NONE,
            move |_, _, _| appeared.owned.set(true),
            move |_, _| vanished.owned.set(false),
        );
        *self.watcher.borrow_mut() = Some(id);
        let state = self.state.clone();
        connection.call(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "ListActivatableNames",
            None,
            None,
            gio::DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
            move |reply| {
                if state.generation.get() != generation {
                    return;
                }
                let listed = reply
                    .ok()
                    .and_then(|reply| reply.get::<(Vec<String>,)>())
                    .is_some_and(|(names,)| names.iter().any(|candidate| candidate == name));
                state.activatable.set(listed);
            },
        );
    }

    #[cfg(not(unix))]
    #[allow(clippy::unused_self)]
    fn start(&self, _application: &gio::Application) {}

    fn stop(&self) {
        if let Some(id) = self.watcher.borrow_mut().take() {
            gio::bus_unwatch_name(id);
        }
        self.state
            .generation
            .set(self.state.generation.get().wrapping_add(1));
        self.state.owned.set(false);
        self.state.activatable.set(false);
    }
}

impl LcmdWindow {
    /// Shows `notice` as a toast or a system notification (see the module
    /// documentation for the rules).
    #[allow(clippy::needless_pass_by_value)]
    pub(crate) fn notify(&self, notice: Notice) {
        let mode = self.config_snapshot().general.notifications;
        let available = mode == NotificationMode::System
            && notice.placement == Placement::Anywhere
            && self.system_notifications_available();
        match route(mode, notice.placement, available) {
            Route::System => self.send_system_notification(&notice),
            Route::Toast => self.show_toast(&notice),
        }
    }

    /// Says that a configuration file could not be read, so that settings do
    /// not fall back to their defaults in silence; `diagnostic` tells which
    /// file, why, and where its copy is.
    pub(crate) fn report_config_problem(&self, diagnostic: &str) {
        let diagnostic = diagnostic.to_owned();
        self.notify(
            Notice::new(gettext(
                "Some settings could not be loaded; defaults are used.",
            ))
            .high()
            .timeout(0)
            .action(gettext("Details"), move |window| {
                let dialog =
                    QuestionDialog::new(Some(&gettext("Configuration")), Some(&diagnostic));
                dialog.set_widget_name("config-problem-dialog");
                dialog.add_response("close", &gettext("Close"));
                dialog.set_default_response(Some("close"));
                dialog.set_close_response("close");
                dialog.present(Some(window));
            }),
        );
    }

    fn system_notifications_available(&self) -> bool {
        #[cfg(test)]
        if let Some(forced) = self.imp().system_available_override.get() {
            return forced;
        }
        self.imp().system_watch.available()
    }

    /// Starts or stops watching the notification service to match the mode
    /// (at startup and when the setting changes).
    pub(crate) fn sync_system_watch(&self) {
        let system = self.config_snapshot().general.notifications == NotificationMode::System;
        let watch = &self.imp().system_watch;
        match (system, self.application()) {
            (true, Some(application)) => watch.start(application.upcast_ref()),
            _ => watch.stop(),
        }
    }

    fn show_toast(&self, notice: &Notice) {
        let toast = adw::Toast::new(&notice.text);
        // Notices quote file names and program output: `&` and `<` are text.
        toast.set_use_markup(false);
        if notice.priority == Priority::High {
            toast.set_priority(adw::ToastPriority::High);
        }
        if let Some(seconds) = notice.timeout {
            toast.set_timeout(seconds);
        }
        if let Some(action) = &notice.action {
            toast.set_button_label(Some(&action.label));
            let weak = self.downgrade();
            let run = action.run.clone();
            let in_panels = action.in_panels;
            toast.connect_button_clicked(move |_| {
                if let Some(window) = weak.upgrade() {
                    if in_panels {
                        window.uncover_panels();
                    }
                    run(&window);
                }
            });
        }
        if notice.id.as_deref() == Some(RENAMED_NOTICE) {
            // Dismissing also takes a waiting toast out of the queue.
            if let Some(previous) = self.imp().renamed_toast.upgrade() {
                previous.dismiss();
            }
            self.imp().renamed_toast.set(Some(&toast));
        }
        let surface = self.covering_toast_overlay();
        let width = surface
            .as_ref()
            .map_or_else(|| self.width(), WidgetExt::width);
        wrap_title(&toast, &notice.text, width);
        if notice.yields {
            let weak = self.downgrade();
            self.imp().yielding_toast.replace(Some(toast.clone()));
            toast.connect_dismissed(move |toast| {
                if let Some(window) = weak.upgrade()
                    && window.imp().yielding_toast.borrow().as_ref() == Some(toast)
                {
                    window.imp().yielding_toast.take();
                }
            });
        } else {
            self.go_before_yielding(&toast);
        }
        let Some(surface) = surface else {
            self.imp().toast_overlay.add_toast(toast);
            return;
        };
        // A notice with something to click, or one that stays until it is
        // closed, must not go away with what it is shown over.
        if notice.action.is_some() || notice.timeout == Some(0) {
            let dismissed = Rc::new(Cell::new(false));
            let flag = dismissed.clone();
            toast.connect_dismissed(move |_| flag.set(true));
            let mut covered = self.imp().covered_toasts.borrow_mut();
            covered.retain(|toast| !toast.dismissed.get());
            covered.push(CoveredToast {
                surface: surface.downgrade(),
                notice: notice.clone(),
                dismissed,
            });
        }
        surface.add_toast(toast);
    }

    /// The overlay over the panels where the user is looking: a dialog with
    /// room for toasts (the Preferences window), else the page over the panels.
    fn covering_toast_overlay(&self) -> Option<adw::ToastOverlay> {
        self.dialog_toast_overlay()
            .or_else(|| super::inline_host::page_toast_overlay(self))
    }

    /// Where a toast about something done just now is seen.
    pub(crate) fn current_toast_overlay(&self) -> adw::ToastOverlay {
        self.covering_toast_overlay()
            .unwrap_or_else(|| self.imp().toast_overlay.get())
    }

    /// Shows `notice` as a toast in `surface` if that can be seen.
    pub(crate) fn notify_in(&self, surface: Option<&adw::ToastOverlay>, notice: Notice) {
        match surface.filter(|surface| surface.is_mapped()) {
            Some(surface) => {
                let toast = adw::Toast::new(&notice.text);
                toast.set_use_markup(false);
                wrap_title(&toast, &notice.text, surface.width());
                toast.set_priority(adw::ToastPriority::High);
                if let Some(seconds) = notice.timeout {
                    toast.set_timeout(seconds);
                }
                surface.add_toast(toast);
            }
            None => self.notify(notice),
        }
    }

    /// Gives `dialog`, whose content is set, room for the toasts that come
    /// while it is shown: they would be behind it otherwise.
    pub(crate) fn host_toasts_in(&self, dialog: &adw::Dialog) {
        let content = dialog.child();
        dialog.set_child(None::<&gtk::Widget>);
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(content.as_ref());
        dialog.set_child(Some(&toasts));
        let weak = self.downgrade();
        // Weak: the handler is the dialog's, which holds the overlay.
        let overlay = toasts.downgrade();
        dialog.connect_closed(move |_| {
            if let (Some(window), Some(toasts)) = (weak.upgrade(), overlay.upgrade()) {
                window.carry_toasts(&toasts);
            }
        });
    }

    /// The toast overlay of the topmost dialog that has one.
    fn dialog_toast_overlay(&self) -> Option<adw::ToastOverlay> {
        let dialogs = self.dialogs();
        (0..dialogs.n_items())
            .rev()
            .filter_map(|index| dialogs.item(index).and_downcast::<adw::Dialog>())
            .find_map(|dialog| dialog.child().and_downcast::<adw::ToastOverlay>())
    }

    /// `surface` goes away: what it still shows and must be kept is shown
    /// again where the user looks next.
    pub(crate) fn carry_toasts(&self, surface: &adw::ToastOverlay) {
        self.carry_removal_toast(surface);
        let mut kept = Vec::new();
        self.imp().covered_toasts.borrow_mut().retain(|toast| {
            let here = toast.surface.upgrade().as_ref() == Some(surface);
            if here && !toast.dismissed.get() {
                kept.push(toast.notice.clone());
            }
            !here
        });
        if kept.is_empty() {
            return;
        }
        let weak = self.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(window) = weak.upgrade() {
                for notice in &kept {
                    window.show_toast(notice);
                }
            }
        });
    }

    /// Closes the dialog and the page over the panels, the page only as far as
    /// it agrees (a tool with unsaved work asks).
    fn uncover_panels(&self) {
        if let Some(dialog) = self.visible_dialog() {
            dialog.close();
        }
        if let Some(id) = super::inline_host::top_id(self) {
            super::inline_host::request_close(self, id);
        }
    }

    /// Shows a toast the caller keeps and dismisses itself (the progress of a
    /// user command script, with its Cancel button).
    pub(crate) fn add_toast(&self, toast: adw::Toast) {
        self.go_before_yielding(&toast);
        let surface = self
            .dialog_toast_overlay()
            .unwrap_or_else(|| self.imp().toast_overlay.get());
        if let Some(title) = toast.title() {
            wrap_title(&toast, &title, surface.width());
        }
        surface.add_toast(toast);
    }

    fn go_before_yielding(&self, toast: &adw::Toast) {
        if self.imp().yielding_toast.borrow().is_some() {
            toast.set_priority(adw::ToastPriority::High);
        }
    }

    fn send_system_notification(&self, notice: &Notice) {
        let title = notice.title.as_deref().unwrap_or("lcmd");
        let token = notice.action.as_ref().map_or(0, |action| {
            self.imp()
                .notice_actions
                .borrow_mut()
                .store(action.run.clone())
        });
        let target = (self.id(), token).to_variant();
        let notification = gio::Notification::new(title);
        notification.set_body(Some(&notice.text));
        notification.set_priority(match notice.priority {
            Priority::High => gio::NotificationPriority::High,
            Priority::Normal => gio::NotificationPriority::Normal,
        });
        if let Some(application) = self.application() {
            if let Some(id) = application.application_id() {
                notification.set_icon(&gio::ThemedIcon::new(id.as_str()));
            }
            // Clicking the notification does what its button does (or just
            // raises the window).
            notification.set_default_action_and_target_value(
                &format!("app.{NOTICE_ACTION}"),
                Some(&target),
            );
            if let Some(action) = &notice.action {
                notification.add_button_with_target_value(
                    &action.label,
                    &format!("app.{NOTICE_ACTION}"),
                    Some(&target),
                );
            }
            #[cfg(test)]
            if self.imp().system_available_override.get().is_some() {
                self.imp()
                    .sent_notifications
                    .borrow_mut()
                    .push(SentNotification {
                        id: notice.id.clone(),
                        title: title.to_owned(),
                        body: notice.text.clone(),
                        button: notice.action.as_ref().map(|action| action.label.clone()),
                        high: notice.priority == Priority::High,
                    });
                return;
            }
            application.send_notification(notice.id.as_deref(), &notification);
        }
    }

    /// Tests: `Some(available)` forces the availability of the system route
    /// and records notifications instead of sending them.
    #[cfg(test)]
    pub(crate) fn set_system_notifications_for_test(&self, forced: Option<bool>) {
        self.imp().system_available_override.set(forced);
    }

    #[cfg(test)]
    pub(crate) fn imp_sent_notifications(&self) -> Vec<SentNotification> {
        self.imp().sent_notifications.borrow().clone()
    }

    /// Runs the button of a system notification and brings the window forward.
    pub(crate) fn run_notice_action(&self, token: u32) {
        self.present();
        let callback = self.imp().notice_actions.borrow_mut().take(token);
        if let Some(callback) = callback {
            callback(self);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_notices_that_may_leave_the_window_go_to_the_system() {
        use NotificationMode::{InApp, System};
        use Placement::{Anywhere, InWindow};
        for (mode, placement, available, expected) in [
            (InApp, Anywhere, true, Route::Toast),
            (InApp, InWindow, true, Route::Toast),
            (System, InWindow, true, Route::Toast),
            (System, Anywhere, true, Route::System),
            (System, Anywhere, false, Route::Toast),
            (System, InWindow, false, Route::Toast),
        ] {
            assert_eq!(
                route(mode, placement, available),
                expected,
                "{mode:?} {placement:?} {available}"
            );
        }
    }

    #[test]
    fn pending_actions_keep_the_newest_and_hand_out_each_once() {
        let mut pending = PendingActions::default();
        let first = pending.store(Rc::new(|_| {}));
        assert_ne!(first, 0);
        for _ in 0..KEPT_CALLBACKS {
            pending.store(Rc::new(|_| {}));
        }
        assert!(pending.take(first).is_none(), "the oldest was dropped");
        let last = pending.store(Rc::new(|_| {}));
        assert!(pending.take(last).is_some());
        assert!(pending.take(last).is_none());
    }
}
