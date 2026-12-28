//! The launch context for every application lcmd starts on the user's behalf.
//!
//! On Wayland a running application may raise its window only with an XDG
//! activation token, which the compositor hands to the display's launch
//! context (`GdkAppLaunchContext`) while the user's click or key is current.
//! Opening a file with an application that is already running (a new tab of
//! the text editor, say) otherwise leaves its window behind lcmd. So every
//! launch from the window gets a context made here, on the main thread, at the
//! moment of the user's action, and carrying the host environment changes of an
//! `AppImage` (`lcmd_gio::apply_host_env`).

use std::process::Command;

use gtk::prelude::*;

/// The launch context of `display`, with the host environment applied.
pub(crate) fn for_display(display: &gtk::gdk::Display) -> gio::AppLaunchContext {
    let context: gio::AppLaunchContext = display.app_launch_context().upcast();
    lcmd_gio::apply_host_env(&context);
    context
}

/// The launch context for a launch started from `widget` (its display).
pub(crate) fn for_widget(widget: &impl IsA<gtk::Widget>) -> gio::AppLaunchContext {
    for_display(&widget.display())
}

/// Gives a program that is started directly (not through GIO) the activation
/// token of `context`, as GIO does for desktop applications: a running
/// application it forwards to can then raise itself.
pub(crate) fn give_activation(command: &mut Command, context: &gio::AppLaunchContext) {
    // X11's launch context reads the name and icon of the application (a
    // missing one is a GLib critical), so describe the program by its command.
    let Ok(info) = gio::AppInfo::create_from_commandline(
        command.get_program(),
        None,
        gio::AppInfoCreateFlags::NONE,
    ) else {
        return;
    };
    if let Some(token) = context.startup_notify_id(Some(&info), &[]) {
        command.env("XDG_ACTIVATION_TOKEN", token.as_str());
        command.env("DESKTOP_STARTUP_ID", token.as_str());
    }
}

/// What the GUI tests can see of the launches: the contexts handed to the
/// launchers they replace (the tests never start programs).
#[cfg(test)]
pub(crate) mod seam {
    use std::cell::RefCell;

    use gtk::prelude::*;

    thread_local! {
        static USED: RefCell<Vec<bool>> = const { RefCell::new(Vec::new()) };
    }

    /// Records whether `context` is the display's launch context.
    pub(crate) fn record(context: Option<&gio::AppLaunchContext>) {
        USED.with(|used| {
            used.borrow_mut()
                .push(context.is_some_and(ObjectExt::is::<gtk::gdk::AppLaunchContext>));
        });
    }

    /// One flag per launch since the last call: was it a display context?
    pub(crate) fn take() -> Vec<bool> {
        USED.with(|used| std::mem::take(&mut *used.borrow_mut()))
    }
}
