//! Dialogs and editors shared by several features.

pub(crate) mod chooser;
pub(crate) mod dialog_defaults;
#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;
pub(crate) mod history_entry;
pub(crate) mod mark_conditions_ui;
pub(crate) mod name_field;
pub(crate) mod pattern_dialog;
pub(crate) mod popover_keys;
pub(crate) mod question_dialog;
pub(crate) mod script_editor;
pub(crate) mod take_over;
