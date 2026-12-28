//! The commands added while lcmd runs (user commands, later plugin commands),
//! one list per process, and the change notification that every command
//! surface listens to.
//!
//! The built-in commands are the constant catalog in
//! [`crate::command_surfaces`]; [`crate::command_surfaces::registry`] and
//! [`crate::command_surfaces::lookup`] merge both. Change this list only
//! through the functions here: each change that alters it calls the
//! listeners once, synchronously, so a surface can rebuild itself. Everything
//! runs on the main thread (the list is thread-local; a test thread has its
//! own, empty list). What a command does is kept by the app layer, see
//! `commands::dynamic_run`.

use std::cell::RefCell;
use std::rc::Rc;

use lcmd_core::{DynamicCommand, DynamicCommandError, DynamicCommands};

/// A surface's handler: `Break` removes it (its widget is gone).
type Listener = Rc<dyn Fn() -> glib::ControlFlow>;

/// Identifies a listener for [`disconnect`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListenerId(u64);

#[derive(Default)]
struct State {
    commands: DynamicCommands,
    listeners: Vec<(ListenerId, Listener)>,
    next_listener: u64,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Fills in the icon and category a command left empty.
fn normalized(mut command: DynamicCommand) -> DynamicCommand {
    if command.icon.trim().is_empty() {
        lcmd_core::DEFAULT_DYNAMIC_ICON.clone_into(&mut command.icon);
    }
    if command.category.trim().is_empty() {
        lcmd_core::DEFAULT_DYNAMIC_CATEGORY.clone_into(&mut command.category);
    }
    command
}

/// Runs `change`; calls the listeners when it changed the list.
fn mutate<T>(change: impl FnOnce(&mut DynamicCommands) -> T) -> T {
    let (result, changed) = STATE.with(|state| {
        let mut state = state.borrow_mut();
        let before = state.commands.version();
        let result = change(&mut state.commands);
        (result, state.commands.version() != before)
    });
    if changed {
        notify();
    }
    result
}

fn notify() {
    // The handlers may add or drop listeners, so run a copy of the list.
    let listeners: Vec<_> = STATE.with(|state| state.borrow().listeners.clone());
    for (id, listener) in listeners {
        if listener() == glib::ControlFlow::Break {
            disconnect(id);
        }
    }
}

/// Adds a command.
///
/// # Errors
/// An id that is not `user.…`/`plugin.…`, or is in use already.
pub fn add(command: DynamicCommand) -> Result<(), DynamicCommandError> {
    mutate(|commands| commands.add(normalized(command)))
}

/// Renames or re-icons the command with this id (its place stays).
///
/// # Errors
/// [`DynamicCommandError::Unknown`] when there is no such command.
pub fn update(command: DynamicCommand) -> Result<(), DynamicCommandError> {
    mutate(|commands| commands.update(normalized(command)))
}

/// Removes a command; its shortcut stays in the configuration (unbound), so
/// adding the same id again brings it back. Reports whether there was one.
#[allow(clippy::must_use_candidate, reason = "the result is informational")]
pub fn remove(id: &str) -> bool {
    mutate(|commands| commands.remove(id))
}

/// Replaces the whole list in one change (for a configuration reload).
/// Returns the entries that were refused.
pub fn replace_all(commands: impl IntoIterator<Item = DynamicCommand>) -> Vec<DynamicCommandError> {
    mutate(|list| list.replace_all(commands.into_iter().map(normalized)))
}

/// The commands, in the order they were added.
#[must_use]
pub fn all() -> Vec<DynamicCommand> {
    STATE.with(|state| state.borrow().commands.iter().cloned().collect())
}

/// One command.
#[must_use]
pub fn get(id: &str) -> Option<DynamicCommand> {
    STATE.with(|state| state.borrow().commands.get(id).cloned())
}

/// Whether a command with this id is registered.
#[must_use]
pub fn contains(id: &str) -> bool {
    STATE.with(|state| state.borrow().commands.get(id).is_some())
}

/// Counts the changes; equal values mean an unchanged list.
#[must_use]
pub fn version() -> u64 {
    STATE.with(|state| state.borrow().commands.version())
}

/// Calls `listener` after every change of the list, until it returns
/// `Break` or is disconnected. Hold only weak references to widgets in it.
pub fn connect_changed(listener: impl Fn() -> glib::ControlFlow + 'static) -> ListenerId {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let id = ListenerId(state.next_listener);
        state.next_listener += 1;
        state.listeners.push((id, Rc::new(listener)));
        id
    })
}

pub fn disconnect(id: ListenerId) {
    STATE.with(|state| {
        state
            .borrow_mut()
            .listeners
            .retain(|(known, _)| *known != id);
    });
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn listeners_run_once_per_change_and_can_leave() {
        let calls = Rc::new(Cell::new(0));
        let id = connect_changed({
            let calls = calls.clone();
            move || {
                calls.set(calls.get() + 1);
                glib::ControlFlow::Continue
            }
        });
        let once = Rc::new(Cell::new(0));
        connect_changed({
            let once = once.clone();
            move || {
                once.set(once.get() + 1);
                glib::ControlFlow::Break
            }
        });
        add(DynamicCommand::new("user.a", "A")).unwrap();
        assert!(add(DynamicCommand::new("user.a", "A")).is_err());
        update(DynamicCommand::new("user.a", "B")).unwrap();
        update(DynamicCommand::new("user.a", "B")).unwrap();
        assert!(remove("user.a"));
        assert!(!remove("user.a"));
        assert_eq!((calls.get(), once.get()), (3, 1));
        disconnect(id);
        add(DynamicCommand::new("user.b", "B")).unwrap();
        assert_eq!(calls.get(), 3);
        assert_eq!(all().len(), 1);
        replace_all([]);
        assert_eq!(all().len(), 0);
    }

    #[test]
    fn empty_icon_and_category_get_the_defaults() {
        add(DynamicCommand::new("user.c", "C")
            .with_icon(" ")
            .with_category(""))
        .unwrap();
        let command = get("user.c").unwrap();
        assert_eq!(command.icon, lcmd_core::DEFAULT_DYNAMIC_ICON);
        assert_eq!(command.category, lcmd_core::DEFAULT_DYNAMIC_CATEGORY);
        assert!(contains("user.c"));
        remove("user.c");
    }
}
