//! Single records of the freedesktop.org trash directories (Linux): finding what a
//! move to the trash made, and using one item, in time that does not grow with the
//! trash.
//!
//! A trashed item is `files/<name>` with its record `info/<name>.trashinfo`; when
//! the name is taken it gets the first free one of `<name>.2`, `<name>.3`, … (the
//! `trash` crate, which lcmd trashes with outside a Flatpak sandbox). So
//! [`watch`] notes, before the move, which of these names are free in the trash
//! directories a source can go to, and reads afterwards only the records that
//! appeared there: an item that was there before is never looked at.
//!
//! Records are data other programs can write: a record is used only in a trash
//! directory the `trash` crate accepts (owner, sticky bit, no link for
//! `$topdir/.Trash`), is opened without following links and is read up to a limit.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustix::fs::{Mode, OFlags};

use super::{SystemTrash, TrashBackend, TrashItem, item_location};
use crate::VfsError;
use crate::location::Location;
use crate::vfs::TrashArrivals;

/// Free names looked at beyond those needed, for what another program trashes
/// under the same name while the job runs.
const SPARE: usize = 4;

/// A record holds a path and a date; more than this is not one.
const RECORD_LIMIT: u64 = 64 * 1024;

const SUFFIX: &str = ".trashinfo";

/// Whether `id` names an item by the path of its record.
pub(super) fn is_record_id(id: &str) -> bool {
    id.starts_with('/') && id.ends_with(SUFFIX)
}

/// The home trash, as the `trash` crate spells it.
pub(super) fn home_trash() -> Option<PathBuf> {
    let set = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    set("XDG_DATA_HOME")
        .map(|data| PathBuf::from(data).join("Trash"))
        .or_else(|| set("HOME").map(|home| PathBuf::from(home).join(".local/share/Trash")))
}

fn record_path(folder: &Path, name: &OsStr) -> PathBuf {
    let mut file = name.to_owned();
    file.push(SUFFIX);
    folder.join("info").join(file)
}

/// Whether neither a record nor data has `name` in the trash directory `folder`.
fn is_free(folder: &Path, name: &OsStr) -> io::Result<bool> {
    for path in [record_path(folder, name), folder.join("files").join(name)] {
        match std::fs::symlink_metadata(path) {
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// The bytes a file name may have on the file systems that hold a trash.
const NAME_MAX: usize = 255;

/// How long a name in a trash directory may be: room for [`SUFFIX`] and for a
/// number (`.2`, up to `.9999999`).
const SLOT_LIMIT: usize = NAME_MAX - SUFFIX.len() - 8;

/// A longer extension is not one; the name is then cut at its end.
const EXTENSION_LIMIT: usize = 32;

/// The name an item called `name` gets in a trash directory, before a number.
/// A name whose record would be too long to be a file name is shortened, keeping
/// its extension. An item is listed only when the path of its record is text, so
/// a name that is none is made one here. The record keeps the name it had.
pub(super) fn slot_name(name: &OsStr) -> OsString {
    let text = name.to_string_lossy();
    if name.len() <= SLOT_LIMIT && name.to_str().is_some() {
        return name.to_owned();
    }
    if text.len() <= SLOT_LIMIT {
        return text.into_owned().into();
    }
    let extension = Path::new(text.as_ref())
        .extension()
        .and_then(OsStr::to_str)
        // With its dot.
        .filter(|extension| extension.len() < EXTENSION_LIMIT)
        .map_or(0, |extension| extension.len() + 1);
    let (stem, extension) = text.split_at(text.len() - extension);
    let stem = &stem[..stem.floor_char_boundary(SLOT_LIMIT - extension.len())];
    format!("{stem}{extension}").into()
}

/// Whether the trash directory `folder` may be used: the home trash, or a folder
/// that is the user's and no link, as are its `files` and `info`. The `trash`
/// crate follows a link in their place, which a prepared disk can point at any
/// folder to have it listed and emptied.
pub(super) fn usable(folder: &Path) -> bool {
    if home_trash().as_deref() == Some(folder) {
        return true;
    }
    let user = nix::unistd::getuid().as_raw();
    let own = |path: &Path| {
        std::fs::symlink_metadata(path).map(|metadata| metadata.is_dir() && metadata.uid() == user)
    };
    matches!(own(folder), Ok(true))
        && ["files", "info"]
            .iter()
            .all(|part| match own(&folder.join(part)) {
                Ok(own) => own,
                Err(error) => error.kind() == io::ErrorKind::NotFound,
            })
}

/// [`usable`] of the folder the record `id` is in.
pub(super) fn usable_record(id: &str) -> bool {
    Path::new(id)
        .parent()
        .and_then(Path::parent)
        .is_some_and(usable)
}

/// The trash directories that may be used.
fn trash_folders() -> HashSet<PathBuf> {
    let mut folders = trash::os_limited::trash_folders().unwrap_or_default();
    folders.retain(|folder| usable(folder));
    folders
}

/// The first `wanted` names for an item called `name` that are free in `folder`;
/// fewer where the folder cannot be looked into or the name gets too long.
fn free_names(folder: &Path, name: &OsStr, wanted: usize) -> Vec<OsString> {
    let mut free = Vec::with_capacity(wanted);
    for number in 1u64.. {
        let mut candidate = name.to_owned();
        if number > 1 {
            candidate.push(format!(".{number}"));
        }
        match is_free(folder, &candidate) {
            Ok(true) => free.push(candidate),
            Ok(false) => {}
            Err(_) => break,
        }
        if free.len() >= wanted {
            break;
        }
    }
    free
}

/// What the relative paths in the records of `folder` are relative to: the folder
/// that holds the home trash, the top folder of the mount for the others.
fn base_of(folder: &Path) -> Option<&Path> {
    let parent = folder.parent()?;
    if parent.file_name() == Some(OsStr::new(".Trash")) {
        parent.parent()
    } else {
        Some(parent)
    }
}

fn percent_decoded(value: &[u8]) -> PathBuf {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value;
    while let Some((&byte, after)) = rest.split_first() {
        let hex = after
            .get(..2)
            .filter(|hex| byte == b'%' && hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(decoded) = hex {
            bytes.push(decoded);
            rest = &after[2..];
        } else {
            bytes.push(byte);
            rest = after;
        }
    }
    OsString::from_vec(bytes).into()
}

/// The original path a record names, by the rules of the `trash` crate.
fn original_path(record: &[u8], base: &Path) -> Option<PathBuf> {
    let mut lines = record.split(|byte| *byte == b'\n');
    if lines.next()?.trim_ascii() != b"[Trash Info]" {
        return None;
    }
    let value = lines.find_map(|line| {
        let at = line.iter().position(|byte| *byte == b'=')?;
        (line[..at].trim_ascii() == b"Path").then(|| line[at + 1..].trim_ascii())
    })?;
    let path = percent_decoded(value);
    if path.file_name().is_none()
        || path.as_os_str().as_bytes().contains(&0)
        || (path.is_relative() && path.components().any(|part| part == Component::ParentDir))
    {
        return None;
    }
    Some(if path.is_relative() {
        base.join(path)
    } else {
        path
    })
}

/// The original path in the record `file`, and when the record was written (to
/// the second, as a deletion date is). `None` for anything but a record.
fn read_record(file: &Path, base: &Path) -> Option<(PathBuf, Option<SystemTime>)> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = std::fs::File::from(rustix::fs::open(file, flags, Mode::empty()).ok()?);
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mut record = Vec::new();
    file.take(RECORD_LIMIT).read_to_end(&mut record).ok()?;
    let written = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|since| UNIX_EPOCH + Duration::from_secs(since.as_secs()));
    Some((original_path(&record, base)?, written))
}

/// Notes the free names before `sources` are moved to the trash; the result tells
/// afterwards which items appeared, as `(original path, location in the trash)`.
/// `None` when the trash directories cannot be told.
pub(super) fn watch(sources: &[PathBuf]) -> Option<TrashArrivals> {
    let mounts = crate::platform::basic_unix::mounts().ok()?;
    let home = home_trash();
    let user = nix::unistd::getuid().as_raw();
    // By folder of the sources: its real path and the top folder of its mount.
    let mut places: HashMap<&Path, Option<(PathBuf, PathBuf)>> = HashMap::new();
    let mut wanted: BTreeMap<(PathBuf, OsString), usize> = BTreeMap::new();
    for source in sources {
        let (Some(parent), Some(name)) = (source.parent(), source.file_name()) else {
            continue;
        };
        let place = places.entry(parent).or_insert_with(|| {
            let real = parent.canonicalize().ok()?;
            let top = mounts
                .iter()
                .map(|mount| mount.mount_point.as_path())
                .filter(|mount| real.starts_with(mount))
                .max_by_key(|mount| mount.as_os_str().len())?
                .to_owned();
            Some((real, top))
        });
        let Some((_, top)) = place else {
            continue;
        };
        let folders = [
            home.clone(),
            Some(top.join(".Trash").join(user.to_string())),
            Some(top.join(format!(".Trash-{user}"))),
        ];
        for folder in folders.into_iter().flatten() {
            *wanted.entry((folder, slot_name(name))).or_default() += 1;
        }
    }
    let free: Vec<(PathBuf, OsString, Vec<OsString>)> = wanted
        .into_iter()
        .map(|((folder, name), count)| {
            let names = free_names(&folder, &name, count.saturating_add(SPARE));
            (folder, name, names)
        })
        .collect();
    Some(Box::new(move || arrived(&free)))
}

fn arrived(free: &[(PathBuf, OsString, Vec<OsString>)]) -> Vec<(PathBuf, Location)> {
    let valid = trash_folders();
    let mut found = Vec::new();
    for (folder, name, slots) in free {
        let (true, Some(base)) = (valid.contains(folder), base_of(folder)) else {
            continue;
        };
        for slot in slots {
            let record = record_path(folder, slot);
            let Some(id) = record.to_str() else {
                continue;
            };
            if std::fs::symlink_metadata(folder.join("files").join(slot)).is_err() {
                continue;
            }
            if let Some((original, _)) = read_record(&record, base)
                && original.file_name().map(slot_name).as_ref() == Some(name)
            {
                found.push((original, item_location(id, &[])));
            }
        }
    }
    found
}

/// Differs once a record came to or left a trash directory: what the listing of
/// the trash shows has then changed. With it the time of the last such change.
/// Reads no record.
pub(super) fn change_stamp() -> Option<(u64, SystemTime)> {
    let mut folders: Vec<PathBuf> = trash_folders().into_iter().collect();
    if folders.is_empty() {
        return None;
    }
    folders.sort();
    let mut hasher = DefaultHasher::new();
    let mut latest = UNIX_EPOCH;
    for folder in folders {
        folder.hash(&mut hasher);
        if let Ok(info) = std::fs::symlink_metadata(folder.join("info")) {
            (info.ino(), info.mtime(), info.mtime_nsec()).hash(&mut hasher);
            latest = info.modified().map_or(latest, |at| latest.max(at));
        }
    }
    Some((hasher.finish(), latest))
}

/// The system trash for items named by the path of their record: each is read on
/// its own.
#[derive(Default)]
pub(super) struct RecordTrash {
    folders: Mutex<HashSet<PathBuf>>,
}

impl RecordTrash {
    fn is_trash_folder(&self, folder: &Path) -> bool {
        let mut known = self.folders.lock().unwrap_or_else(PoisonError::into_inner);
        if !known.contains(folder) {
            // Another mount may have come since.
            *known = trash_folders();
        }
        known.contains(folder) && usable(folder)
    }

    fn item(&self, id: &str) -> Option<TrashItem> {
        let record = Path::new(id);
        let stem = record.file_name()?.to_str()?.strip_suffix(SUFFIX)?;
        let info = record.parent()?;
        let folder = info.parent()?;
        if info.file_name()? != "info" || !self.is_trash_folder(folder) {
            return None;
        }
        let (original, deleted) = read_record(record, base_of(folder)?)?;
        let path = folder.join("files").join(stem);
        let data = std::fs::symlink_metadata(&path).ok()?;
        Some(TrashItem {
            id: id.to_owned(),
            name: original.file_name()?.to_owned(),
            original_path: original,
            deleted,
            size: (!data.is_dir()).then_some(data.len()),
            is_dir: data.is_dir(),
            link: data
                .is_symlink()
                .then(|| std::fs::read_link(path).ok())
                .flatten()
                .map(PathBuf::into_os_string),
        })
    }
}

impl TrashBackend for RecordTrash {
    fn list(&self) -> Result<Vec<TrashItem>, VfsError> {
        SystemTrash.list()
    }

    fn find(&self, id: &str) -> Result<Option<TrashItem>, VfsError> {
        Ok(self.item(id))
    }

    fn lists_to_find(&self) -> bool {
        false
    }

    fn content(&self, item: &TrashItem) -> Option<Location> {
        SystemTrash.content(item)
    }

    fn restore(&self, item: &TrashItem, destination: &Path) -> Result<(), VfsError> {
        SystemTrash.restore(item, destination)
    }

    fn purge(&self, item: &TrashItem) -> Result<(), VfsError> {
        SystemTrash.purge(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_names_its_path_as_the_trash_crate_reads_it() {
        let base = Path::new("/mnt/disk");
        let record = |text: &str| original_path(text.as_bytes(), base);
        assert_eq!(
            record("[Trash Info]\nPath=/a%20b/c%25\nPath=/d\n"),
            Some("/a b/c%".into())
        );
        assert_eq!(
            record("[Trash Info]\r\nDeletionDate=x\r\n Path = dir/f \r\n"),
            Some("/mnt/disk/dir/f".into())
        );
        for bad in [
            "Path=/a\n",
            "[Trash Info]\n",
            "[Trash Info]\nPath=../etc/passwd\n",
            "[Trash Info]\nPath=/a%00\n",
            "[Trash Info]\nPath=/\n",
        ] {
            assert_eq!(record(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_long_name_is_shortened_at_a_character_and_keeps_its_extension() {
        let slot = |name: &str| slot_name(OsStr::new(name)).into_string().unwrap();
        let short = "a".repeat(SLOT_LIMIT);
        assert_eq!(slot(&short), short);
        for name in [
            format!("{}.txt", "a".repeat(251)),
            format!("{}.txt", "\u{444}".repeat(125)),
            format!("a{}", "\u{444}".repeat(127)),
            format!(".{}", "h".repeat(254)),
            format!("x.{}", "e".repeat(253)),
        ] {
            assert!(name.len() <= NAME_MAX, "{}", name.len());
            let slot = slot(&name);
            assert!(slot.len() <= SLOT_LIMIT, "{}", slot.len());
            assert!(slot.len() >= SLOT_LIMIT - 1, "{}", slot.len());
            if let Some(stem) = slot.strip_suffix(".txt") {
                assert!(name.starts_with(stem));
            } else {
                assert_ne!(Path::new(&name).extension(), Some(OsStr::new("txt")));
                assert!(name.starts_with(&slot));
            }
        }
    }

    /// A record is read only as a file of a trash directory: no link, and nothing
    /// that only looks like a trash directory.
    #[test]
    fn only_records_of_trash_directories_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Trash");
        std::fs::create_dir_all(folder.join("info")).unwrap();
        std::fs::create_dir_all(folder.join("files")).unwrap();
        std::fs::write(folder.join("files/x"), "x").unwrap();
        let record = folder.join("info/x.trashinfo");
        std::fs::write(&record, "[Trash Info]\nPath=/home/user/x\n").unwrap();
        assert!(read_record(&record, dir.path()).is_some());
        let id = record.to_str().unwrap();
        assert!(is_record_id(id));
        assert_eq!(RecordTrash::default().find(id).unwrap(), None);

        let link = folder.join("info/link.trashinfo");
        std::os::unix::fs::symlink(&record, &link).unwrap();
        assert!(read_record(&link, dir.path()).is_none());
    }
}
