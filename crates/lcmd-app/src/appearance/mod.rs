//! Look of the app: icon theme and accent, fonts, and the date and size formats.

pub(crate) mod cover_picture;
pub(crate) mod date_format;
pub(crate) mod desktop;
pub(crate) mod font_settings;
#[cfg(test)]
#[path = "tests/mod.rs"]
pub(crate) mod gui_tests;
pub(crate) mod icon_aliases;
pub(crate) mod kept_icons;
pub(crate) mod name_order;
pub(crate) mod size_format;
pub(crate) mod skin_add;
mod skin_icons;
#[cfg(windows)]
pub(crate) use skin_icons::remove_left_folders;
mod skin_pictures;
pub(crate) mod skins;
pub(crate) mod theming;

/// An icon search path without the folders the program wrote itself: the themes
/// made of a skin's icons and the icons put into the interface theme.
pub(crate) fn installed_icon_path(path: Vec<std::path::PathBuf>) -> Vec<std::path::PathBuf> {
    icon_aliases::without(skin_icons::without(path, &skin_icons::root()))
}
