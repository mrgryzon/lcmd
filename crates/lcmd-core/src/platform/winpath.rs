//! Windows spellings of paths a user types or pastes into the path bar.
//!
//! Pure string handling, so it is tested on every platform; the app applies it
//! on Windows only. `C:\Users`, `c:/users`, `\\?\C:\Users`, `\\?\UNC\srv\share`
//! and `//srv/share` all name ordinary Win32 paths; the verbatim prefix is
//! dropped (unless the path does not work without it), slashes become
//! backslashes and a bare drive (`D:`) becomes the drive's root.
//!
//! Windows drops dots and spaces at the end of a name (`notes.` is read as
//! `notes`) unless the path has the prefix. A file that has such a name (made
//! by WSL, a Linux share or a program using the prefix) is therefore listed
//! with [`exact`], so that what is done with it reaches it and not its plain
//! namesake.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// Longest path that works without the `\\?\` prefix (`MAX_PATH` minus the
/// terminating NUL); longer ones keep it.
const MAX_PLAIN_PATH: usize = 259;

fn has_drive(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Whether `text` starts with a drive letter and a colon (`C:`, `c:\x`).
#[must_use]
pub fn starts_with_drive(text: &str) -> bool {
    has_drive(text)
}

/// The path as Windows spells it plainly; text that is not a drive path, a
/// UNC path or a verbatim path is returned unchanged.
#[must_use]
pub fn normalize(text: &str) -> Cow<'_, str> {
    let slashed = text.replace('/', "\\");
    let plain = if let Some(rest) = slashed
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| slashed.strip_prefix(r"\\.\UNC\"))
    {
        if needs_verbatim(rest) {
            return Cow::Owned(slashed);
        }
        format!(r"\\{rest}")
    } else if let Some(rest) = slashed
        .strip_prefix(r"\\?\")
        .or_else(|| slashed.strip_prefix(r"\\.\"))
        .filter(|rest| has_drive(rest))
    {
        if rest.len() <= MAX_PLAIN_PATH && !needs_verbatim(rest) {
            rest.to_owned()
        } else {
            return Cow::Owned(slashed);
        }
    } else if has_drive(&slashed) || slashed.starts_with(r"\\") {
        slashed
    } else {
        return Cow::Borrowed(text);
    };
    // "D:" alone is "the current directory of D"; a file manager means its root.
    if plain.len() == 2 && has_drive(&plain) {
        return Cow::Owned(format!("{plain}\\"));
    }
    Cow::Owned(plain)
}

/// Whether a name in the Windows path `text` is read as another one without
/// the `\\?\` prefix: it ends in a dot or a space.
#[must_use]
pub fn needs_verbatim(text: &str) -> bool {
    text.split(['\\', '/'])
        .any(|name| name != "." && name != ".." && name.ends_with(['.', ' ']))
}

/// The absolute drive or UNC path `text` with the `\\?\` prefix, when it
/// does not name its file without it; `None` otherwise.
#[must_use]
pub fn verbatim(text: &str) -> Option<String> {
    let slashed = text.replace('/', "\\");
    if slashed.starts_with(r"\\?\") || !needs_verbatim(&slashed) {
        return None;
    }
    if let Some(share) = slashed.strip_prefix(r"\\") {
        (!share.starts_with(r".\")).then(|| format!(r"\\?\UNC\{share}"))
    } else {
        (has_drive(&slashed) && slashed[2..].starts_with('\\')).then(|| format!(r"\\?\{slashed}"))
    }
}

/// `path`, of an existing file, in the spelling that reaches that file (see
/// [`verbatim`]); unchanged outside Windows.
#[must_use]
pub fn exact(path: PathBuf) -> PathBuf {
    match path.to_str().filter(|_| cfg!(windows)).and_then(verbatim) {
        Some(spelled) => PathBuf::from(spelled),
        None => path,
    }
}

/// `path` without a `\\?\` prefix it does not need (see [`normalize`]);
/// unchanged outside Windows.
#[must_use]
pub fn plain(path: &Path) -> PathBuf {
    match path.to_str() {
        Some(text) if cfg!(windows) && text.starts_with(r"\\?\") => {
            PathBuf::from(normalize(text).into_owned())
        }
        _ => path.to_path_buf(),
    }
}

/// What a user typed or pasted as a path: [`normalize`] on Windows, the text
/// unchanged elsewhere (where `\` is an ordinary file name character).
#[must_use]
pub fn typed_path(text: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        normalize(text)
    } else {
        Cow::Borrowed(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_paths_use_backslashes() {
        assert_eq!(normalize(r"C:\Users"), r"C:\Users");
        assert_eq!(normalize("c:/users"), r"c:\users");
        assert_eq!(normalize("C:/Users/me/"), r"C:\Users\me\");
        assert_eq!(normalize("D:"), r"D:\");
        assert_eq!(normalize("d:"), r"d:\");
    }

    #[test]
    fn verbatim_prefixes_are_dropped_when_the_path_is_short() {
        assert_eq!(normalize(r"\\?\C:\Users\me"), r"C:\Users\me");
        assert_eq!(
            normalize(r"\\?\UNC\server\share\dir"),
            r"\\server\share\dir"
        );
        assert_eq!(normalize("//?/C:/Users"), r"C:\Users");
        let long = format!(r"\\?\C:\{}", "a".repeat(300));
        assert_eq!(normalize(&long), long);
    }

    #[test]
    fn names_ending_in_a_dot_or_space_keep_the_prefix() {
        for (plain, spelled) in [
            (r"C:\a\trail.", r"\\?\C:\a\trail."),
            (r"C:\a\space ", r"\\?\C:\a\space "),
            (r"C:\dir.\inside.txt", r"\\?\C:\dir.\inside.txt"),
            (r"\\srv\share\trail.", r"\\?\UNC\srv\share\trail."),
        ] {
            assert_eq!(verbatim(plain).as_deref(), Some(spelled), "{plain}");
            assert_eq!(verbatim(spelled), None, "{spelled}");
            assert_eq!(normalize(spelled), spelled, "{spelled}");
        }
        for plain in [
            r"C:\a\file.txt",
            r"C:\a\.hidden",
            r"C:\a\..\b",
            r"C:\",
            r"\\.\pipe\name.",
            "relative.",
        ] {
            assert_eq!(verbatim(plain), None, "{plain}");
        }
    }

    #[test]
    fn unc_paths_keep_server_and_share() {
        assert_eq!(normalize(r"\\server\share"), r"\\server\share");
        assert_eq!(normalize("//server/share/dir"), r"\\server\share\dir");
    }

    #[test]
    fn everything_else_is_left_alone() {
        for text in [
            "",
            "~",
            "~/docs",
            "docs/sub",
            "/etc",
            r"\Users",
            "1:/x",
            "smb://h/s",
        ] {
            assert_eq!(normalize(text), text, "{text}");
        }
        assert!(starts_with_drive("C:"));
        assert!(starts_with_drive(r"c:\x"));
        assert!(!starts_with_drive("ab:"));
        assert!(!starts_with_drive("smb://host"));
    }
}
