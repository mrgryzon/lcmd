//! The lexical check of link targets, shared by extraction (`lcmd-core`) and
//! the archive index: a link that leaves its folder is never followed.

use std::path::{Component, Path};

use crate::archive::member_names::windows_component;

/// Whether a link stored at `member` and pointing to `target` stays inside
/// the extraction directory. The check is lexical, so `..` is only accepted
/// before the first name: in `a/b/..` the `a/b` may itself be a link (to `..`,
/// say) and the real `..` of where it leads can be outside the directory.
/// The parents of `member` are real directories (`ensure_safe_parent`), so
/// leading `..` components are resolved correctly. Targets that are absolute
/// on Windows (`\\server\share`, `\etc`, `C:\Users`, `C:x`: links of NTFS
/// volumes) are refused on every system, as they are on Windows.
pub fn symlink_target_safe(member: &Path, target: &Path) -> bool {
    if target.is_absolute()
        || windows_rooted(target)
        || target
            .components()
            .any(|c| matches!(c, Component::Prefix(_)))
    {
        return false;
    }
    let mut resolved = member
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .to_path_buf();
    let mut seen_name = false;
    for component in target.components() {
        match component {
            Component::Normal(value) => {
                seen_name = true;
                resolved.push(value);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if seen_name || !resolved.pop() {
                    return false;
                }
            }
            Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}

/// Whether `target` starts with a root or a drive in Windows notation (`\`,
/// `X:`), which a Unix path reads as part of a name.
pub fn windows_rooted(target: &Path) -> bool {
    let bytes = target.as_os_str().as_encoded_bytes();
    bytes.first() == Some(&b'\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// The target `target` of a link in an archive as Windows needs it: separated
/// by `\`, as Windows does not follow a relative link with `/`, without empty
/// and `.` components, and every name as Unpack writes a member of that name
/// ([`windows_component`]), so no name holds a `:` (a drive or a named stream)
/// or turns into `..` when Windows drops a trailing space. An absolute or drive
/// target only gets its separators replaced and stays absolute: check the
/// result with [`symlink_target_safe`] before a link is made with it.
pub fn windows_target(target: &str) -> String {
    if target.starts_with('/') || windows_rooted(Path::new(target)) {
        return target.replace('/', "\\");
    }
    let mut written = String::with_capacity(target.len());
    for part in target.split(['/', '\\']) {
        if matches!(part, "" | ".") {
            continue;
        }
        if !written.is_empty() {
            written.push('\\');
        }
        if part == ".." {
            written.push_str(part);
        } else {
            written.push_str(&windows_component(part));
        }
    }
    if written.is_empty() && !target.is_empty() {
        written.push('.');
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_targets_have_backslashes_and_names_windows_can_store() {
        for (target, written) in [
            ("../b/file", "..\\b\\file"),
            ("..\\b/file", "..\\b\\file"),
            ("./b//file/", "b\\file"),
            ("..", ".."),
            ("./", "."),
            ("", ""),
            // No drive and no named stream, also not once `./` is gone.
            ("./C:x", "C\u{FF1A}x"),
            ("a/C:/x", "a\\C\u{FF1A}\\x"),
            ("file:stream", "file\u{FF1A}stream"),
            // Windows would read these as `..`.
            ("a/.. /x", "a\\..\u{2420}\\x"),
            (".../x", "..\u{FF0E}\\x"),
            ("nul", "nul_"),
        ] {
            assert_eq!(windows_target(target), written, "{target}");
        }
    }

    #[test]
    fn absolute_windows_targets_stay_absolute_and_are_refused() {
        for (target, written) in [
            ("/etc", "\\etc"),
            ("\\etc", "\\etc"),
            ("//server/share", "\\\\server\\share"),
            ("\\\\server\\share", "\\\\server\\share"),
            ("//?/C:/x", "\\\\?\\C:\\x"),
            ("\\\\?\\C:\\x", "\\\\?\\C:\\x"),
            ("/\\?/UNC/server/share", "\\\\?\\UNC\\server\\share"),
            ("C:x", "C:x"),
            ("c:/x", "c:\\x"),
        ] {
            assert_eq!(windows_target(target), written, "{target}");
            assert!(
                !symlink_target_safe(Path::new("a/link"), Path::new(&written)),
                "{target}"
            );
        }
    }

    /// Windows splits at `\`, so what is one odd name on Unix climbs there.
    #[cfg(windows)]
    #[test]
    fn backslash_targets_cannot_climb_out() {
        for target in ["..\\..\\x", "..\\../x", "b\\..\\..\\..\\x", "b\\.."] {
            let written = windows_target(target);
            for target in [target, &written] {
                assert!(
                    !symlink_target_safe(Path::new("a/link"), Path::new(target)),
                    "{target}"
                );
            }
        }
    }
}
