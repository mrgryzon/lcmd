//! What the commands added at run time do, and how the window follows their
//! list ([`lcmd_app::dynamic_commands`]).
//!
//! Every such command runs through the one window action
//! [`DYNAMIC_ACTION`](lcmd_app::command_surfaces::DYNAMIC_ACTION), with the
//! command id as its parameter, so menus, the toolbar, the function-key bar,
//! the palette and shortcuts need no action of their own per command. The
//! action finds the command's handler here. When the list changes, each
//! window rebuilds its toolbar, function-key bar and menu and installs its
//! shortcuts again; the palette and the keyboard and toolbar editors read the
//! list when they open (the editors also refresh while open).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_app::command_surfaces::DYNAMIC_ACTION;
use lcmd_core::{DynamicCommand, DynamicCommandError};

use crate::window::LcmdWindow;

/// What a command does when it runs in a window.
pub(crate) type Handler = Rc<dyn Fn(&LcmdWindow)>;

thread_local! {
    static HANDLERS: RefCell<HashMap<String, Handler>> = RefCell::default();
}

/// Adds a command and the handler that runs it.
///
/// # Errors
/// An invalid or repeated id (see [`lcmd_app::dynamic_commands::add`]).
pub(crate) fn add(
    command: DynamicCommand,
    handler: impl Fn(&LcmdWindow) + 'static,
) -> Result<(), DynamicCommandError> {
    let id = command.id.clone();
    // The handler goes in first: the listeners run during `add` and the
    // command may already be run from the menu they build.
    let previous =
        HANDLERS.with(|handlers| handlers.borrow_mut().insert(id.clone(), Rc::new(handler)));
    let result = lcmd_app::dynamic_commands::add(command);
    if result.is_err() {
        HANDLERS.with(|handlers| {
            let mut handlers = handlers.borrow_mut();
            match previous {
                Some(previous) => handlers.insert(id, previous),
                None => handlers.remove(&id),
            };
        });
    }
    result
}

/// Renames or re-icons a command; its handler stays.
///
/// # Errors
/// [`DynamicCommandError::Unknown`].
pub(crate) fn update(command: DynamicCommand) -> Result<(), DynamicCommandError> {
    lcmd_app::dynamic_commands::update(command)
}

/// Removes a command and its handler (its shortcut and toolbar entry stay in
/// the configuration).
pub(crate) fn remove(id: &str) -> bool {
    let removed = lcmd_app::dynamic_commands::remove(id);
    HANDLERS.with(|handlers| handlers.borrow_mut().remove(id));
    removed
}

/// Replaces the commands whose id starts with `prefix` by `commands`, in one
/// change of the list.
pub(crate) fn replace_prefixed(prefix: &str, commands: Vec<(DynamicCommand, Handler)>) {
    let mut list: Vec<DynamicCommand> = lcmd_app::dynamic_commands::all()
        .into_iter()
        .filter(|command| !command.id.starts_with(prefix))
        .collect();
    HANDLERS.with(|handlers| {
        let mut handlers = handlers.borrow_mut();
        handlers.retain(|id, _| !id.starts_with(prefix));
        for (command, handler) in commands {
            handlers.insert(command.id.clone(), handler);
            list.push(command);
        }
    });
    lcmd_app::dynamic_commands::replace_all(list);
}

fn handler(id: &str) -> Option<Handler> {
    HANDLERS.with(|handlers| handlers.borrow().get(id).cloned())
}

/// Installs the window action that runs the commands.
pub(crate) fn install_action(window: &LcmdWindow) {
    let action = gio::SimpleAction::new(DYNAMIC_ACTION, Some(glib::VariantTy::STRING));
    let weak = window.downgrade();
    action.connect_activate(move |_, parameter| {
        let (Some(window), Some(id)) = (weak.upgrade(), parameter.and_then(|p| p.str())) else {
            return;
        };
        crate::diagnostics::command(id);
        match handler(id) {
            Some(handler) if lcmd_app::dynamic_commands::contains(id) => handler(&window),
            // A stale menu item or button of a command that was just removed.
            _ => eprintln!("Command is not available: {id}"),
        }
    });
    window.add_action(&action);
}

/// Makes `window` follow the list: on every change its surfaces and
/// shortcuts are rebuilt. The listener ends with the window.
pub(crate) fn follow_changes(window: &LcmdWindow) {
    let weak = window.downgrade();
    lcmd_app::dynamic_commands::connect_changed(move || {
        let Some(window) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        window.dynamic_commands_changed();
        glib::ControlFlow::Continue
    });
}
