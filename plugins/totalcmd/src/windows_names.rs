//! What Windows can call a file, and Linux paths for Windows programs: Wine shows the whole
//! file system as a drive.

use crate::temporary::is_device;

/// The longest path most plugins have room for, in UTF-16 units (`MAX_PATH` without the
/// final NUL).
const MAX_PATH: usize = 259;

/// The absolute path `path` on the drive that shows `/`; `None` when Windows cannot
/// express it.
pub fn to_windows(path: &str, drive: char) -> Option<String> {
    let mut windows = format!("{drive}:");
    for part in path.strip_prefix('/')?.split('/') {
        if !part.is_empty() {
            if !is_possible(part) {
                return None;
            }
            windows.push('\\');
            windows.push_str(part);
        }
    }
    if !windows.contains('\\') {
        windows.push('\\');
    }
    (windows.encode_utf16().count() <= MAX_PATH).then_some(windows)
}

pub fn is_possible_in_name(c: char) -> bool {
    !c.is_ascii_control() && !"\\/:*?\"<>|".contains(c)
}

/// Whether Windows can have a file of this name, and finds the file it means.
pub fn is_possible(name: &str) -> bool {
    name.chars().all(is_possible_in_name) && !name.ends_with(['.', ' ']) && !is_device(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_get_the_form_of_windows() {
        for (path, expected) in [
            ("/", "Z:\\"),
            ("/a", "Z:\\a"),
            ("/home/me//Żółw 1/a.b.7z", "Z:\\home\\me\\Żółw 1\\a.b.7z"),
            ("/.hidden/com10/nullable", "Z:\\.hidden\\com10\\nullable"),
        ] {
            assert_eq!(to_windows(path, 'Z').as_deref(), Some(expected));
        }
        for path in [
            "a",
            "",
            "/a\\b",
            "/a:b",
            "/a./b",
            "/a ",
            "/x/..",
            "/./x",
            "/nul",
            "/Con.txt/a",
            "/a*",
            "/a?",
            "/a\"b",
            "/<a",
            "/a>",
            "/a|b",
            "/a\nb",
            "/COM1.7z",
            "/lpt¹",
        ] {
            assert_eq!(to_windows(path, 'Z'), None, "{path:?}");
        }
        assert!(to_windows(&format!("/{}", "ż".repeat(256)), 'Z').is_some());
        assert!(to_windows(&format!("/{}", "ż".repeat(257)), 'Z').is_none());
    }
}
