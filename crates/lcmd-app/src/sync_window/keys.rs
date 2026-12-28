//! The keys of the Synchronize window. Every one is a command with a
//! configurable shortcut (`commands/command_surfaces.rs`, ids `sync.*`); this
//! matches key presses against them.

use gtk::prelude::*;

use super::selection::{Ui, editing_text, focus_of};
use super::widget;
use crate::viewer::navigation::accelerator_matches;
use crate::window::LcmdWindow;

/// What a command of the window does.
#[derive(Clone, Copy)]
enum Run {
    /// Focuses the widget with this id.
    Focus(&'static str),
    /// Opens the popover of the menu button or drop-down with this id.
    Open(&'static str),
    /// Clicks the button with this id (when it can be clicked).
    Click(&'static str),
    /// Runs an action of the result list (not while a text field has the focus).
    List(&'static str),
}

/// The commands of the window: id and what it does.
const COMMANDS: [(&str, Run); 18] = [
    ("sync.run-compare", Run::Click("compare")),
    ("sync.synchronize", Run::Click("synchronize")),
    ("sync.swap", Run::Click("swap")),
    ("sync.focus-left", Run::Focus("left")),
    ("sync.focus-right", Run::Focus("right")),
    ("sync.options", Run::Open("options_button")),
    ("sync.show-filter", Run::Open("filter")),
    ("sync.filter-results", Run::Focus("name_filter")),
    ("sync.cycle-action", Run::List("cycle")),
    ("sync.copy-right", Run::List("copy-right")),
    ("sync.copy-left", Run::List("copy-left")),
    ("sync.delete-left", Run::List("delete-left")),
    ("sync.delete-right", Run::List("delete-right")),
    ("sync.skip", Run::List("skip")),
    ("sync.default-action", Run::List("default")),
    ("sync.select-all", Run::List("select-all")),
    ("sync.select-none", Run::List("select-none")),
    ("sync.invert", Run::List("invert")),
];

/// The one list command that is not in the table above (it has no menu item of
/// its own name).
const COPY_PATH: (&str, Run) = ("sync.copy-path", Run::List("copy-path"));

/// The commands as configured: id, what it does and its accelerators.
fn matching(
    parent: &LcmdWindow,
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> Option<Run> {
    let configured = parent.keymap_bindings();
    COMMANDS
        .iter()
        .chain([&COPY_PATH])
        .find(|(id, _)| {
            lcmd_app::command_surfaces::shortcut_only_bindings(id, &configured)
                .iter()
                .any(|accelerator| accelerator_matches(accelerator, key, modifiers))
        })
        .map(|(_, run)| *run)
}

/// Whether the event is the shortcut of viewing a file (F3).
fn is_view(parent: &LcmdWindow, key: gtk::gdk::Key, modifiers: gtk::gdk::ModifierType) -> bool {
    lcmd_app::command_surfaces::effective_accels(&parent.keymap_bindings())
        .remove("file.view")
        .is_some_and(|accels| {
            accels
                .iter()
                .any(|accelerator| accelerator_matches(accelerator, key, modifiers))
        })
}

fn run(builder: &gtk::Builder, ui: &Ui, host: &gtk::Widget, command: Run) -> bool {
    match command {
        Run::Focus(id) => {
            widget::<gtk::MenuButton>(builder, "options_button").popdown();
            widget::<gtk::Widget>(builder, id).grab_focus();
        }
        Run::Open(id) => {
            let target: gtk::Widget = widget(builder, id);
            if let Some(button) = target.downcast_ref::<gtk::MenuButton>() {
                button.popup();
            } else if target.is_visible()
                && target.parent().is_some_and(|parent| parent.is_visible())
            {
                target.grab_focus();
                target.activate();
            }
        }
        Run::Click(id) => {
            let button: gtk::Button = widget(builder, id);
            if button.is_sensitive() {
                widget::<gtk::MenuButton>(builder, "options_button").popdown();
                button.emit_clicked();
            }
        }
        Run::List(name) => {
            if editing_text(host) {
                return false;
            }
            gtk::prelude::ActionGroupExt::activate_action(&ui.group, name, None);
        }
    }
    true
}

/// Installs the key handling on the content of the window or page.
pub(super) fn install(host: &gtk::Widget, builder: &gtk::Builder, ui: &Ui, parent: &LcmdWindow) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let builder = builder.downgrade();
    let parent = parent.downgrade();
    let weak = host.downgrade();
    let ui = ui.downgrade();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let (Some(builder), Some(parent), Some(host), Some(ui)) = (
            builder.upgrade(),
            parent.upgrade(),
            weak.upgrade(),
            Ui::upgrade(&ui),
        ) else {
            return glib::Propagation::Proceed;
        };
        // The compare view has its own keys (some of them the same).
        if ui.compare_open.get() {
            return glib::Propagation::Proceed;
        }
        let stop = |done| {
            if done {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        };
        if let Some(command) = matching(&parent, key, modifiers) {
            return stop(run(&builder, &ui, &host, command));
        }
        if editing_text(&host) {
            return glib::Propagation::Proceed;
        }
        // Without the lock keys (Caps Lock, Num Lock).
        let held = modifiers & gtk::accelerator_get_default_mod_mask();
        let menu_key = key == gtk::gdk::Key::Menu
            || key == gtk::gdk::Key::F10 && held == gtk::gdk::ModifierType::SHIFT_MASK;
        let in_list = focus_of(&host).is_some_and(|focus| focus.is_ancestor(&ui.results.view));
        if menu_key && in_list {
            ui.popup_menu();
            return glib::Propagation::Stop;
        }
        // Space toggles the focused row (Ctrl+Space is built into the list).
        if key == gtk::gdk::Key::space
            && held.is_empty()
            && !focus_of(&host).is_some_and(|focus| focus.is::<gtk::Button>())
        {
            return stop(ui.toggle_focused());
        }
        if is_view(&parent, key, modifiers) && ui.focused_index().is_some() {
            gtk::prelude::ActionGroupExt::activate_action(&ui.group, "compare", None);
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    host.add_controller(keys);
}
