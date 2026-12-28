//! The keys of Multi-rename. Every one is a command with a configurable
//! shortcut (`commands/command_surfaces.rs`, ids `rename.*`); this matches key
//! presses against them.

use std::rc::Rc;

use gtk::prelude::*;

use super::multi_rename::Tool;
use super::multi_rename_preview::Show;
use crate::viewer::navigation::accelerator_matches;
use crate::window::LcmdWindow;

/// What a command of the tool does.
#[derive(Clone, Copy)]
enum Run {
    /// Focuses the field with this id (on the Steps page).
    Field(&'static str),
    /// Opens the popover of the menu button with this id.
    Popup(&'static str),
    /// Runs an action of the `rename` group.
    Action(&'static str),
    Rename,
    Undo,
    Results,
    List,
    Filter,
    Script,
}

/// The commands of the tool: id and what it does.
const COMMANDS: [(&str, Run); 21] = [
    ("rename.run", Run::Rename),
    ("rename.focus-name", Run::Field("name_mask")),
    ("rename.focus-extension", Run::Field("ext_mask")),
    ("rename.focus-search", Run::Field("search")),
    ("rename.focus-replace", Run::Field("replace")),
    ("rename.focus-list", Run::List),
    ("rename.presets", Run::Popup("presets")),
    ("rename.counter", Run::Popup("counter_button")),
    ("rename.options", Run::Popup("options_button")),
    ("rename.filter", Run::Filter),
    ("rename.script-page", Run::Script),
    ("rename.add-step", Run::Action("add-step")),
    ("rename.duplicate-step", Run::Action("duplicate-step")),
    ("rename.remove-step", Run::Action("remove-step")),
    ("rename.step-up", Run::Action("step-up")),
    ("rename.step-down", Run::Action("step-down")),
    ("rename.next-step", Run::Action("next-step")),
    ("rename.previous-step", Run::Action("previous-step")),
    ("rename.item-up", Run::Action("item-up")),
    ("rename.item-down", Run::Action("item-down")),
    ("rename.undo-batch", Run::Undo),
];

/// The command that is not in the table above.
const RESULTS: (&str, Run) = ("rename.results", Run::Results);

fn matching(
    parent: &LcmdWindow,
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> Option<Run> {
    let configured = parent.keymap_bindings();
    COMMANDS
        .iter()
        .chain([&RESULTS])
        .find(|(id, _)| {
            lcmd_app::command_surfaces::shortcut_only_bindings(id, &configured)
                .iter()
                .any(|accelerator| accelerator_matches(accelerator, key, modifiers))
        })
        .map(|(_, run)| *run)
}

/// Whether the event is a shortcut of the panel command `id` (F3, F4).
fn is_panel_key(
    parent: &LcmdWindow,
    id: &str,
    key: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> bool {
    lcmd_app::command_surfaces::effective_accels(&parent.keymap_bindings())
        .remove(id)
        .is_some_and(|accels| {
            accels
                .iter()
                .any(|accelerator| accelerator_matches(accelerator, key, modifiers))
        })
}

fn run(tool: &Rc<Tool>, command: Run) {
    match command {
        Run::Field(id) => tool.focus_field(id),
        Run::Popup(id) => tool.popup(id),
        Run::Action(name) => tool.activate(name),
        Run::Rename => tool.apply(),
        Run::Undo => tool.undo_if_possible(),
        Run::Results => tool.results_if_possible(),
        Run::List => tool.focus_list(),
        Run::Filter => tool.popup("filter"),
        Run::Script => tool.toggle_page(),
    }
}

/// Installs the key handling on the content of the window or page.
pub(super) fn install(content: &gtk::Widget, tool: &Rc<Tool>, parent: &LcmdWindow) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(tool);
    let parent = parent.downgrade();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let (Some(tool), Some(parent)) = (weak.upgrade(), parent.upgrade()) else {
            return glib::Propagation::Proceed;
        };
        if let Some(command) = matching(&parent, key, modifiers) {
            run(&tool, command);
            return glib::Propagation::Stop;
        }
        // Without the lock keys (Caps Lock, Num Lock).
        let held = modifiers & gtk::accelerator_get_default_mod_mask();
        if key == gtk::gdk::Key::Escape && held.is_empty() {
            // A field has its own handling (the completion list comes first).
            if !tool.editing_text() && !tool.in_popover() && tool.preview_show() != Show::All {
                tool.clear_filter();
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
        }
        if tool.list_has_focus() {
            let menu_key = key == gtk::gdk::Key::Menu
                || key == gtk::gdk::Key::F10 && held == gtk::gdk::ModifierType::SHIFT_MASK;
            if menu_key {
                tool.popup_menu();
                return glib::Propagation::Stop;
            }
            if is_panel_key(&parent, "file.view", key, modifiers) {
                tool.activate("view");
                return glib::Propagation::Stop;
            }
            if is_panel_key(&parent, "file.edit", key, modifiers) {
                tool.activate("edit");
                return glib::Propagation::Stop;
            }
        }
        glib::Propagation::Proceed
    });
    content.add_controller(keys);
}
