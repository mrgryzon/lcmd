//! The F3 viewer and the metadata view.

pub(crate) mod document_view;
pub(crate) mod full_screen;
#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;
pub(crate) mod member_load;
pub(crate) mod metadata_view;
pub(crate) mod navigation;
pub(crate) mod pictures;
pub(crate) mod view_memory;
pub(crate) mod viewer_integration;
pub(crate) mod viewer_widget;
