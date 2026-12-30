//! Application model: state, reducer, session, sort order, commands and the panel-level helpers that turn them into UI models.
//!
//! Every module here is re-exported at the crate root under its old path
//! (`lcmd_core::ops`, `crate::state`, …).

pub mod address;
pub mod auto_panels;
pub mod clipboard_files;
pub mod clipboard_text;
pub mod command;
pub mod context_menu;
pub mod custom_columns;
pub mod grid_nav;
pub mod name_order;
pub mod optional_columns;
pub mod places;
pub mod saved_folder;
pub mod session;
pub mod sort;
pub mod state;
pub mod store;
pub mod windows_clipboard;
pub mod windows_drag;
