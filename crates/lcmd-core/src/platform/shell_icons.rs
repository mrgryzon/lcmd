//! The icons Windows Explorer shows for files and folders.
//!
//! On Windows the functions ask the shell (`SHGetFileInfoW` for the index of
//! the icon, the system image list for the pixels) and return the icon as
//! RGBA pixels; on every other platform they return `None`. They may be
//! called from any thread (a worker initialises COM for itself) and never
//! show a dialog. Nothing is cached here: the caller keeps what it needs.
//!
//! `shell_icon_for_extension` never touches the disk (the shell is told the
//! file does not need to exist); `shell_icon_for_file` reads the real file, for
//! the types whose icon is stored in each file (`.exe`, `.ico`, `.lnk`, ...),
//! and can be slow on a network drive: call it off the main thread only.

use std::path::Path;

#[cfg(windows)]
#[allow(unsafe_code)]
#[path = "shell_icons_windows.rs"]
mod imp;

/// An icon as 8-bit RGBA pixels, rows from the top, straight (not
/// premultiplied) alpha: `pixels.len() == width * height * 4`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// File name extensions whose icon is stored in each file (or chosen by it),
/// so the extension alone does not tell the icon. Lower case, with the dot.
const PER_FILE_EXTENSIONS: [&str; 11] = [
    ".exe",
    ".ico",
    ".lnk",
    ".url",
    ".cpl",
    ".scr",
    ".msc",
    ".appref-ms",
    ".cur",
    ".ani",
    ".msi",
];

/// Whether the icon of a file named `name` is the file's own (see
/// [`shell_icon_for_file`]) and not the one of its type.
#[must_use]
pub fn has_per_file_icon(name: &str) -> bool {
    let lower = name.to_lowercase();
    PER_FILE_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

/// The pixel size of the shell's icon list that serves icons of `size_px`:
/// the smallest of 16, 32, 48 and 256 that is at least `size_px` (256 for
/// anything larger). Icons come in exactly these sizes.
#[must_use]
pub fn icon_class_size(size_px: u32) -> u32 {
    match size_px {
        0..=16 => 16,
        17..=32 => 32,
        33..=48 => 48,
        _ => 256,
    }
}

/// The shell's icon for files with the extension `ext` (with or without the
/// dot; empty for files without one) or for a folder, for icons of about
/// `size_px` pixels (see [`icon_class_size`]). `None` when the shell has no
/// icon or this is not Windows.
#[must_use]
pub fn shell_icon_for_extension(ext: &str, is_dir: bool, size_px: u32) -> Option<RgbaImage> {
    #[cfg(windows)]
    {
        imp::icon_for_extension(ext, is_dir, size_px)
    }
    #[cfg(not(windows))]
    {
        let _ = (ext, is_dir, size_px);
        None
    }
}

/// The shell's icon of the existing file or folder `path`. `None` when it does
/// not exist, has no icon or this is not Windows.
#[must_use]
pub fn shell_icon_for_file(path: &Path, size_px: u32) -> Option<RgbaImage> {
    #[cfg(windows)]
    {
        imp::icon_for_file(path, size_px)
    }
    #[cfg(not(windows))]
    {
        let _ = (path, size_px);
        None
    }
}

/// Turns the bottom-up or top-down BGRA pixels of a DIB into straight RGBA.
/// `mask` (one byte per pixel, non-zero = transparent) gives the alpha of
/// icons whose colour bitmap has none: such an icon has alpha 0 everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn bgra_to_rgba(bgra: &mut [u8], mask: Option<&[u8]>) {
    let has_alpha = bgra.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0);
    for (index, pixel) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        pixel.swap(0, 2);
        if !has_alpha {
            let transparent = mask.is_some_and(|mask| mask.get(index).is_some_and(|m| *m != 0));
            pixel[3] = if transparent { 0 } else { 255 };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_file_extensions_are_recognised_in_any_case() {
        assert!(has_per_file_icon("setup.EXE"));
        assert!(has_per_file_icon("Shortcut.lnk"));
        assert!(!has_per_file_icon("notes.txt"));
        assert!(!has_per_file_icon("exe"));
    }

    #[test]
    fn icon_sizes_round_up_to_the_shell_sizes() {
        assert_eq!(icon_class_size(16), 16);
        assert_eq!(icon_class_size(24), 32);
        assert_eq!(icon_class_size(48), 48);
        assert_eq!(icon_class_size(64), 256);
    }

    #[test]
    fn bgra_is_swapped_and_keeps_existing_alpha() {
        let mut pixels = vec![1, 2, 3, 128, 4, 5, 6, 0];
        bgra_to_rgba(&mut pixels, Some(&[1, 1]));
        assert_eq!(pixels, [3, 2, 1, 128, 6, 5, 4, 0]);
    }

    #[test]
    fn an_icon_without_alpha_takes_it_from_the_mask() {
        let mut pixels = vec![1, 2, 3, 0, 4, 5, 6, 0];
        bgra_to_rgba(&mut pixels, Some(&[0, 1]));
        assert_eq!(pixels, [3, 2, 1, 255, 6, 5, 4, 0]);
        let mut pixels = vec![1, 2, 3, 0];
        bgra_to_rgba(&mut pixels, None);
        assert_eq!(pixels[3], 255);
    }

    #[cfg(not(windows))]
    #[test]
    fn other_platforms_have_no_shell_icons() {
        assert!(shell_icon_for_extension(".txt", false, 32).is_none());
        assert!(shell_icon_for_file(Path::new("/"), 32).is_none());
    }
}
