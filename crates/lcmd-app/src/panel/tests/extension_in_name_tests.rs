use super::{column_shown, names_split};

#[test]
fn ext_column_needs_separate_mode_and_the_view_modes_flag() {
    assert!(column_shown("ext", true, true));
    assert!(!column_shown("ext", true, false));
    assert!(!column_shown("ext", false, true));
    assert!(!column_shown("ext", false, false));
    for id in ["name", "size", "modified", "attrs"] {
        assert!(column_shown(id, true, false));
        assert!(!column_shown(id, false, false));
    }
}

#[test]
fn names_drop_the_extension_only_while_ext_is_shown() {
    assert!(names_split(Some(true), true));
    // In-name mode, or Ext hidden by the view mode: nothing may be lost.
    assert!(!names_split(Some(true), false));
    assert!(!names_split(Some(false), true));
    assert!(!names_split(None, true));
}

#[test]
fn folder_names_of_roots_and_folders() {
    use super::folder_name;
    use std::path::Path;
    assert_eq!(folder_name(Path::new("/")), "/");
    assert_eq!(folder_name(Path::new("/home/user/docs")), "docs");
    assert_eq!(folder_name(Path::new("/home/user/docs/")), "docs");
}

#[cfg(windows)]
#[test]
fn folder_names_of_windows_roots() {
    use super::folder_name;
    use std::path::Path;
    assert_eq!(folder_name(Path::new(r"C:\")), "C:");
    assert_eq!(folder_name(Path::new(r"d:\")), "D:");
    assert_eq!(folder_name(Path::new(r"\\?\C:\")), "C:");
    assert_eq!(folder_name(Path::new(r"C:\Users\me")), "me");
    assert_eq!(folder_name(Path::new(r"\\server\share\")), "share");
    assert_eq!(folder_name(Path::new(r"\\server\share\dir")), "dir");
}
