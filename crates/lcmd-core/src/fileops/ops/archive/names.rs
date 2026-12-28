use std::borrow::Cow;
use std::io::{self};
use std::path::{Component, Path, PathBuf};

use crate::VfsError;
use crate::i18n::gettext;

use crate::vfs::archive::member_names::{MemberNames, NameRefusal, normalize};

pub(super) fn io_error(path: &Path, error: io::Error) -> VfsError {
    VfsError::from_io(&path.display().to_string(), error)
}

pub(super) fn invalid(path: &Path, reason: impl Into<String>) -> VfsError {
    VfsError::InvalidArchive {
        location: path.display().to_string(),
        reason: reason.into(),
        diagnosis: None,
    }
}

/// `text`, a path of this system, with `/` between its components, as archives
/// write it. `\` separates on Windows only; elsewhere it is a character of a
/// name and stays.
pub(super) fn slashed(text: &str) -> Cow<'_, str> {
    slashed_for(text, cfg!(windows))
}

fn slashed_for(text: &str, windows: bool) -> Cow<'_, str> {
    if windows && text.contains('\\') {
        Cow::Owned(text.replace('\\', "/"))
    } else {
        Cow::Borrowed(text)
    }
}

/// The relative path `path` of this system (of a source, or where one goes in
/// an archive) as the name of a member.
pub(super) fn checked_name(path: &Path) -> Result<String, VfsError> {
    let text = path
        .to_str()
        .ok_or_else(|| invalid(path, "archive paths must be valid UTF-8"))?;
    let normalized = safe_member(&slashed(text))?;
    Ok(slashed(&normalized.to_string_lossy()).into_owned())
}

/// What is known about a `\` in the names of an archive type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Backslashes {
    /// A character of the name: ZIP, TAR and 7z.
    Kept,
    /// It may separate folders: the types of plugins, which need not say.
    Unknown,
}

/// Why the source with the relative path `path` is not packed for a `\` in its
/// name; `None` when it is. Never on Windows, where no name has one.
///
/// Also where `\` is kept, a name that would be a way out of the destination
/// for a program that takes it for a separator (`..\x`, `\etc`, `C:\x`) is not
/// written: the archive would look like, and be, an attack on Windows.
pub(super) fn backslash_refusal(path: &Path, backslashes: Backslashes) -> Option<String> {
    let mut found = false;
    for component in path.components() {
        let name = component.as_os_str().as_encoded_bytes();
        if cfg!(windows) || !name.contains(&b'\\') {
            continue;
        }
        found = true;
        let drive = name[0].is_ascii_alphabetic() && name[1] == b':';
        if name[0] == b'\\' || drive || name.split(|&byte| byte == b'\\').any(|part| part == b"..")
        {
            return Some(gettext(
                // Translators: why a file or folder was not packed into an archive; shown after its path. Its name is something like "..\x" or "C:\x".
                "the name contains a backslash and would lead out of the destination folder when the archive is unpacked on Windows",
            ));
        }
    }
    (found && backslashes == Backslashes::Unknown).then(|| {
        gettext(
            // Translators: why a file or folder was not packed into an archive; shown after its path.
            "the name contains a backslash, which this archive type may not be able to store",
        )
    })
}

/// The name a ZIP archive stores for the member `name`. libarchive (bsdtar,
/// the archive functions of GNOME) takes `\` for a separator, also in a name
/// made on Unix, unless the name has a `/`: `./` gives it one, and every
/// reader drops that.
pub(super) fn zip_stored_name(name: String) -> String {
    if name.contains('\\') && !name.contains('/') {
        format!("./{name}")
    } else {
        name
    }
}

pub(crate) fn safe_member(name: &str) -> Result<PathBuf, VfsError> {
    if name.is_empty() || name.starts_with('/') || name.starts_with('\\') {
        return Err(invalid(
            Path::new(name),
            "unsafe absolute or empty archive path",
        ));
    }
    let mut path = PathBuf::new();
    for (index, component) in name.split('/').enumerate() {
        match component {
            "" | "." => {}
            ".." => return Err(invalid(Path::new(name), "archive path escapes its root")),
            // A drive on Windows; elsewhere `:` is a name character.
            _ if cfg!(windows) && index == 0 && component.contains(':') => {
                return Err(invalid(Path::new(name), "archive path has a drive prefix"));
            }
            _ => path.push(component),
        }
    }
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(invalid(Path::new(name), "unsafe archive path"));
    }
    Ok(path)
}

/// Where Unpack writes the member stored as `raw` (a folder when `is_dir`):
/// the path the archive browser shows it at, from the same [`MemberNames`]
/// fed with every member in archive order (see
/// [`crate::vfs::archive::member_names`]); empty for the root folder. A
/// member whose name cannot be represented is skipped: `None` (the caller
/// reports it, as the archive, when the whole archive is unpacked).
pub(super) fn placed_member(
    names: &mut MemberNames,
    raw: &[u8],
    is_dir: bool,
    archive: &Path,
) -> Result<Option<PathBuf>, VfsError> {
    let Ok(placement) = names.place_tracked(raw, is_dir) else {
        return Ok(None);
    };
    let path = placement.path;
    plain_member(&path, archive)?;
    Ok(Some(path))
}

/// Refuses a member path that is not made of plain components only (what
/// [`MemberNames`] gives always is; checked again before anything is written).
pub(super) fn plain_member(path: &Path, archive: &Path) -> Result<(), VfsError> {
    if path
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
    {
        Ok(())
    } else {
        Err(invalid(archive, "unsafe archive path"))
    }
}

/// A name 7-Zip or unrar listed (or a path they wrote under the staging
/// folder) as the browser shows it ([`normalize`]). Refused when it cannot be
/// represented, is empty or had to be changed (an absolute name, `..`, a
/// character Windows does not allow): the tool itself writes the members
/// into the staging folder under the names it lists, so such an archive is
/// not handed to it (browsing and copying read members through the tool's
/// output instead, under the safe names).
pub(super) fn external_member(name: &str, archive: &Path) -> Result<PathBuf, VfsError> {
    let normalized = normalize(name.as_bytes(), cfg!(windows))
        .map_err(|refusal| invalid(archive, refusal.text()))?;
    if normalized.changed {
        return Err(invalid(archive, "unsafe archive path"));
    }
    let path = normalized.path;
    if path.as_os_str().is_empty() {
        return Err(invalid(archive, "unsafe absolute or empty archive path"));
    }
    plain_member(&path, archive)?;
    Ok(path)
}

/// A name 7-Zip or unrar listed, as the browser shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ListedName {
    pub(super) path: PathBuf,
    /// Windows does not allow the name as it is stored (`con`, `dot.`, `a:b`),
    /// so the member goes by another one. Such an archive is not handed to the
    /// tool to unpack (see [`external_member`]), but read through its output.
    pub(super) renamed: bool,
}

/// [`ListedName`] of `name` on Windows (`windows`) or another system, with the
/// separators as the tool prints them. Refused, like by [`external_member`],
/// when the name is empty or anything but a relative path below the archive on
/// any system: an absolute name, one with a drive or `..`.
pub(super) fn listed_member(
    name: &str,
    archive: &Path,
    windows: bool,
) -> Result<ListedName, VfsError> {
    let name = slashed_for(name, windows);
    let refused = |refusal: NameRefusal| invalid(archive, refusal.text());
    // Without the names of Windows, only what is refused changes a name.
    if normalize(name.as_bytes(), false).map_err(refused)?.changed {
        return Err(invalid(archive, "unsafe archive path"));
    }
    let normalized = normalize(name.as_bytes(), windows).map_err(refused)?;
    if normalized.path.as_os_str().is_empty() {
        return Err(invalid(archive, "unsafe absolute or empty archive path"));
    }
    plain_member(&normalized.path, archive)?;
    Ok(ListedName {
        path: normalized.path,
        renamed: normalized.changed,
    })
}

/// A member path the archive browser shows. On Unix every character but `/` may
/// be in a name.
pub(super) fn shown_member(path: &Path, archive: &Path) -> Result<PathBuf, VfsError> {
    if cfg!(windows) {
        safe_member(&slashed(&path.to_string_lossy()))
    } else {
        selected_member(path, archive)
    }
}

/// A selected member path as given (a path the browser shows): plain
/// components only, not empty.
pub(super) fn selected_member(path: &Path, archive: &Path) -> Result<PathBuf, VfsError> {
    let path: PathBuf = path
        .components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect();
    if path.as_os_str().is_empty() {
        return Err(invalid(archive, "unsafe absolute or empty archive path"));
    }
    plain_member(&path, archive)?;
    Ok(path)
}

pub(super) fn selected_path(selected: Option<&[PathBuf]>, path: &Path) -> bool {
    selected.is_none_or(|items| {
        items
            .iter()
            .any(|selected| path == selected || path.starts_with(selected))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backslash_separates_on_windows_only() {
        let kept =
            |windows: &str, unix: &str| if cfg!(windows) { windows } else { unix }.to_owned();
        for (path, windows) in [("q\\x27.txt", "q/x27.txt"), ("a/b\\c", "a/b/c")] {
            assert_eq!(checked_name(Path::new(path)).unwrap(), kept(windows, path));
        }
        // Never a way out, whatever separates.
        for path in ["/x", "\\x", "../x", "a/../../x", ""] {
            assert!(checked_name(Path::new(path)).is_err(), "{path}");
        }
        #[cfg(windows)]
        for path in ["..\\x", "a\\..\\x", "C:\\x", "C:x"] {
            assert!(checked_name(Path::new(path)).is_err(), "{path}");
        }
    }

    #[test]
    fn a_name_windows_does_not_allow_is_listed_under_another() {
        let archive = Path::new("a.7z");
        for (stored, shown) in [
            ("con", "con_"),
            ("nul.txt", "nul_.txt"),
            ("dot.", "dot\u{FF0E}"),
            ("space ", "space\u{2420}"),
            ("both. ", "both.\u{2420}"),
            ("a:b", "a\u{FF1A}b"),
            ("C:x", "C\u{FF1A}x"),
            ("d\\what?", "d/what\u{FF1F}"),
            (".. /x", "..\u{2420}/x"),
        ] {
            let listed = listed_member(stored, archive, true).unwrap();
            assert_eq!(listed.path, Path::new(shown), "{stored}");
            assert!(listed.renamed, "{stored}");
        }
        for stored in ["plain", "d\\e", "./x", "a/./b"] {
            assert!(!listed_member(stored, archive, true).unwrap().renamed);
        }
        #[cfg(unix)]
        for stored in ["con", "dot.", "a:b", "d\\what?"] {
            let listed = listed_member(stored, archive, false).unwrap();
            assert_eq!(listed.path, Path::new(stored));
            assert!(!listed.renamed);
        }
    }

    #[test]
    fn a_listed_name_that_leads_out_is_refused_whatever_else_is_in_it() {
        for stored in [
            "",
            ".",
            "..",
            "../con",
            "con/../../x",
            "con/../x",
            "/con",
            "/a:b",
            "C:/con",
            "C:",
            "\0con",
        ] {
            for windows in [true, false] {
                let listed = listed_member(stored, Path::new("a.7z"), windows);
                assert!(listed.is_err(), "{stored:?} {listed:?}");
            }
        }
        for stored in [
            "..\\con",
            "a:b\\..\\..\\x",
            "\\con",
            "\\\\server\\a:b",
            "\\\\?\\C:\\x",
            "C:\\con",
        ] {
            let listed = listed_member(stored, Path::new("a.7z"), true);
            assert!(listed.is_err(), "{stored} {listed:?}");
        }
    }

    #[test]
    fn names_that_would_lead_out_on_windows_are_refused() {
        let refused = |path: &str, backslashes| backslash_refusal(Path::new(path), backslashes);
        for path in ["a", "a/b", "C:x", "a:b", "...", "a..b/c"] {
            assert_eq!(refused(path, Backslashes::Unknown), None, "{path}");
        }
        for path in ["a\\b", "x\\", "d/a\\b", "a\\...", "a\\..b", "ab:\\x"] {
            assert_eq!(refused(path, Backslashes::Kept), None, "{path}");
            let unknown = refused(path, Backslashes::Unknown);
            assert_eq!(unknown.is_some(), cfg!(unix), "{path}");
        }
        for path in [
            "\\",
            "\\etc",
            "\\\\server\\x",
            "..\\x",
            "a\\..",
            "a\\..\\b",
            "C:\\x",
            "c:x\\y",
            "d/..\\x",
            "d/C:\\x",
            "..\\d/x",
        ] {
            for backslashes in [Backslashes::Kept, Backslashes::Unknown] {
                assert_eq!(refused(path, backslashes).is_some(), cfg!(unix), "{path}");
            }
        }
    }
}
