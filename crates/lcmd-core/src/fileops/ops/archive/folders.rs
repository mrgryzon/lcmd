//! "Put each archive in its own folder" of Unpack: the name of the folder an
//! archive is unpacked into, and the folder itself, which must not be left
//! behind empty when nothing was unpacked.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lcmd_vfs::info::NameRules;

use super::conflicts::{Folding, fold_path};
use crate::vfs::archive::{ArchiveFormat, fat, vdisk};
use crate::{CancelToken, EntryKind, Location, VfsError, VfsRegistry};

/// Endings of files that are opened as archives by their content only, so no
/// format lists them: programs (self-extracting archives, `AppImage`), Snap
/// packages and other `SquashFS` images, raw CD images, messages saved by Outlook,
/// mailboxes.
const CONTENT_SUFFIXES: &[&str] = &[
    ".exe",
    ".appimage",
    ".snap",
    ".sfs",
    ".bin",
    ".msg",
    ".oft",
    ".mbox",
    ".mbx",
];

/// The name used when nothing of the archive's name can be.
const LAST_RESORT: &str = "archive";

/// The longest stem kept (a number still fits below the usual limit of 255).
const MAX_STEM_BYTES: usize = 240;

/// Where each of `archives` is unpacked when every one gets a folder of its
/// own in `target`: the archive's name without its archive ending
/// ([`folder_stem`]). No two get the same folder (`a.zip` and `a.7z`; also
/// names that differ only in case where the target ignores case): the later one
/// gets `a (2)`, as it does when something that is not a folder has the name.
/// An existing folder is used.
#[must_use]
pub fn unpack_folders(registry: &VfsRegistry, archives: &[PathBuf], target: &Path) -> Vec<PathBuf> {
    folders(registry, archives, target, Folding::Real)
}

fn folders(
    registry: &VfsRegistry,
    archives: &[PathBuf],
    target: &Path,
    folding: Folding,
) -> Vec<PathBuf> {
    let formats = registry.archives();
    let rules = if cfg!(windows) {
        NameRules::windows()
    } else {
        NameRules::posix()
    };
    let occupied = |path: &Path| {
        let location = Location::local(path);
        registry
            .resolve(&location)
            .stat(&location)
            .is_ok_and(|entry| !matches!(entry.kind, EntryKind::Dir))
    };
    let mut folds = None;
    let mut taken: Vec<PathBuf> = Vec::with_capacity(archives.len());
    for archive in archives {
        let name = archive.file_name().unwrap_or_default();
        let stem = folder_stem(name, formats.formats(), &rules);
        let mut number = 1_u64;
        let folder = loop {
            let folder = target.join(numbered(&stem, number));
            let shared = taken.iter().any(|other| {
                *other == folder
                    || (fold_path(other) == fold_path(&folder)
                        && *folds.get_or_insert_with(|| folding.may_fold(target)))
            });
            if !shared && !occupied(&folder) {
                break folder;
            }
            number += 1;
        };
        taken.push(folder);
    }
    taken
}

/// `stem`, or `stem (number)` from the second on.
fn numbered(stem: &OsStr, number: u64) -> OsString {
    let mut name = stem.to_os_string();
    if number > 1 {
        name.push(format!(" ({number})"));
    }
    name
}

/// The name of the folder the archive named `name` is unpacked into: without
/// the number of a volume (`x.7z.001`), the longest ending that one of
/// `formats` (those of plugins too), a disk image or a floppy image has, and
/// the part number of a RAR set (`x.part1.rar`). A name of nothing but the
/// ending (`.zip`) or an unknown ending still gives a usable name, one that
/// follows `rules`.
#[must_use]
pub fn folder_stem(
    name: &OsStr,
    formats: &[Arc<dyn ArchiveFormat>],
    rules: &NameRules,
) -> OsString {
    let lowercase = name.as_encoded_bytes().to_ascii_lowercase();
    let known = |name: &[u8]| {
        formats
            .iter()
            .flat_map(|format| {
                format
                    .suffixes()
                    .iter()
                    .map(str::to_ascii_lowercase)
                    .collect::<Vec<_>>()
            })
            .chain(
                vdisk::CONTAINERS
                    .iter()
                    .flat_map(|kind| kind.container().suffixes())
                    .chain(fat::FLOPPY_SUFFIXES)
                    .chain(CONTENT_SUFFIXES)
                    .map(|suffix| (*suffix).to_owned()),
            )
            .filter(|suffix| name.ends_with(suffix.as_bytes()))
            .map(|suffix| suffix.len())
            .max()
    };
    let mut length = lowercase.len();
    // `name.7z.001`, `name.zip.001`, or a split raw image `name.001`.
    if let Some((before, number)) = split_last_dot(&lowercase)
        && number.len() >= 3
        && number.iter().all(u8::is_ascii_digit)
        && (matches!(number, b"000" | b"001") || known(before).is_some())
    {
        length = before.len();
    }
    if let Some(suffix) = known(&lowercase[..length]) {
        let ending = &lowercase[length - suffix..length];
        length -= suffix;
        if matches!(ending, b".rar" | b".exe")
            && let Some((before, part)) = split_last_dot(&lowercase[..length])
            && let Some(digits) = part.strip_prefix(b"part")
            && !digits.is_empty()
            && digits.iter().all(u8::is_ascii_digit)
        {
            length = before.len();
        }
    }
    usable(prefix(name, length), name, rules)
}

fn split_last_dot(name: &[u8]) -> Option<(&[u8], &[u8])> {
    let dot = name.iter().rposition(|byte| *byte == b'.')?;
    Some((&name[..dot], &name[dot + 1..]))
}

/// The first `length` bytes of `name`, cut before an ASCII byte or at its end.
fn prefix(name: &OsStr, length: usize) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        OsStr::from_bytes(&name.as_bytes()[..length]).to_os_string()
    }
    #[cfg(not(unix))]
    {
        // Lowercasing ASCII keeps lengths, and Windows names are Unicode but
        // for unpaired surrogates, which are replaced.
        let bytes = &name.as_encoded_bytes()[..length];
        String::from_utf8_lossy(bytes).into_owned().into()
    }
}

/// `stem` as the name of a folder that follows `rules`; where it is no name at
/// all, the archive's name without its leading dots.
fn usable(stem: OsString, name: &OsStr, rules: &NameRules) -> OsString {
    let nameless = |name: &OsStr| {
        name.as_encoded_bytes()
            .iter()
            .all(|b| matches!(b, b'.' | b' '))
    };
    let mut stem = if nameless(&stem) {
        let bytes = name.as_encoded_bytes();
        let dots = bytes.iter().take_while(|byte| **byte == b'.').count();
        match name.to_str() {
            Some(name) => OsString::from(&name[dots..]),
            None => OsString::from(LAST_RESORT),
        }
    } else {
        stem
    };
    if rules.forbid_trailing_dot_or_space || stem.len() > MAX_STEM_BYTES {
        let mut text = stem.to_string_lossy().into_owned();
        let mut end = text.len().min(MAX_STEM_BYTES);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        if rules.forbid_trailing_dot_or_space {
            text.truncate(text.trim_end_matches(['.', ' ']).len());
        }
        stem = text.into();
    }
    if let Some(text) = stem.to_str() {
        let mut text: String = text
            .chars()
            .map(|ch| {
                if rules.forbidden_chars.contains(ch)
                    || rules.forbid_control_chars && u32::from(ch) < 0x20
                {
                    '_'
                } else {
                    ch
                }
            })
            .collect();
        let end = text.find('.').unwrap_or(text.len());
        let device = text[..end].trim_end_matches(' ');
        if rules
            .reserved_names
            .iter()
            .any(|reserved| reserved.eq_ignore_ascii_case(device))
        {
            text.insert(end, '_');
        }
        stem = text.into();
    }
    if nameless(&stem) {
        LAST_RESORT.into()
    } else {
        stem
    }
}

/// The folder of its own an archive is unpacked into, and the folders that
/// were missing on the way to it when the job began.
pub(super) struct OwnFolder {
    /// The folder first, then its missing parents, the deepest first.
    missing: Vec<Location>,
}

impl OwnFolder {
    /// Looks at `folder` before the job writes. A link there is refused: the
    /// name was chosen for a folder, and a link would lead elsewhere.
    pub(super) fn prepare(registry: &VfsRegistry, folder: &Path) -> Result<Self, VfsError> {
        let mut missing = Vec::new();
        for path in folder.ancestors() {
            let location = Location::local(path);
            match registry.resolve(&location).stat(&location) {
                Err(VfsError::NotFound(_)) => missing.push(location),
                Ok(entry) if path == folder && !matches!(entry.kind, EntryKind::Dir) => {
                    return Err(super::names::invalid(
                        folder,
                        crate::n_!("the folder to unpack into is a file or a link"),
                    ));
                }
                _ => break,
            }
        }
        Ok(Self { missing })
    }

    /// Removes what the job made, where it holds folders only: nothing was
    /// unpacked. What was there before the job stays.
    pub(super) fn remove_if_empty(&self, registry: &VfsRegistry) {
        let mut missing = self.missing.iter();
        let Some(folder) = missing.next() else {
            return;
        };
        if !holds_folders_only(registry, folder) || !remove_folders(registry, folder) {
            return;
        }
        for parent in missing {
            // Refused when something else is in it.
            if registry.resolve(parent).remove(parent, false).is_err() {
                break;
            }
        }
    }
}

/// The entries of `folder`; `None` when it cannot be listed.
fn children(registry: &VfsRegistry, folder: &Location) -> Option<Vec<crate::Entry>> {
    let mut found = Vec::new();
    registry
        .resolve(folder)
        .read_dir(folder, &CancelToken::default(), &mut |entries| {
            found.extend(entries);
        })
        .ok()?;
    Some(found)
}

fn holds_folders_only(registry: &VfsRegistry, folder: &Location) -> bool {
    children(registry, folder).is_some_and(|entries| {
        entries.iter().all(|entry| {
            matches!(entry.kind, EntryKind::Dir) && holds_folders_only(registry, &entry.location)
        })
    })
}

fn remove_folders(registry: &VfsRegistry, folder: &Location) -> bool {
    children(registry, folder).is_some_and(|entries| {
        entries
            .iter()
            .all(|entry| remove_folders(registry, &entry.location))
    }) && registry.resolve(folder).remove(folder, false).is_ok()
}

#[cfg(test)]
#[path = "folders_tests.rs"]
mod tests;
