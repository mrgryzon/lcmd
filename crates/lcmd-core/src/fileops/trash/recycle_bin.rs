//! The records of the Windows Recycle Bin: listing a full bin quickly, and
//! finding what a move to it made in time that does not grow with the bin.
//!
//! Each drive has `$Recycle.Bin\<SID of the user>`. A recycled item is
//! `$R<name>` there, with its record `$I<name>`: the original path, the size and
//! the time of the deletion. So [`Watch`] notes the names of the records before
//! the move and reads afterwards only those that were not there: an item that
//! was in the bin before is never looked at.
//!
//! Records are data other programs can write: a record is read up to a limit,
//! only from a plain file, and, after a delete, counts only for exactly the path
//! that was deleted. Whatever cannot be told for sure is [`Arrived::Unclear`]
//! or [`Scanned::Unclear`], and the caller asks the shell instead.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

#[cfg(windows)]
use super::{SystemTrash, TrashBackend, item_location};
use crate::vfs::CancelToken;
#[cfg(windows)]
use crate::vfs::TrashArrivals;

/// The longest record: a header and a path of 32 767 UTF-16 units with its end.
const RECORD_LIMIT: u64 = 28 + 2 * 32_768;

/// The first batch of a listing is small, to be on the screen at once.
const FIRST_BATCH: usize = 200;
/// How many records are read before the next batch is handed over.
const BATCH: usize = 1000;
/// Opening a small file waits (for a virus scanner too) more than it computes.
const READERS: usize = 8;

/// An item of a bin: what its record says and what the folder of the bin says
/// about its data.
#[derive(Debug)]
pub(super) struct Found {
    /// The data (`$R…`).
    pub data: PathBuf,
    pub original: PathBuf,
    /// Seconds since 1970, negative where the record does not tell.
    pub deleted: i64,
    /// Of the data itself, not of what a link leads to.
    pub metadata: std::fs::Metadata,
}

/// How the reading of a bin folder ended.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Scanned {
    Complete,
    /// A record could not be read or understood; the others were handed over.
    Unclear,
    Cancelled,
}

/// Reads the items of the bin folder `folder`, handing them over in batches; a
/// folder that is not there has none. The folder is listed once, which also
/// gives size and kind of the data, and then only the records are opened.
pub(super) fn scan(
    folder: &Path,
    cancel: &CancelToken,
    sink: &mut dyn FnMut(Vec<Found>),
) -> io::Result<Scanned> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Scanned::Complete),
        Err(error) => return Err(error),
    };
    // By what follows `$R` and `$I`.
    let mut data = HashMap::new();
    let mut records = Vec::new();
    let mut scanned = Scanned::Complete;
    for entry in entries {
        if cancel.is_cancelled() {
            return Ok(Scanned::Cancelled);
        }
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if let Some(suffix) = name.strip_prefix("$R") {
            data.insert(suffix.to_owned(), entry);
        } else if let Some(suffix) = name.strip_prefix("$I") {
            if entry.file_type()?.is_file() {
                records.push((suffix.to_owned(), entry.path()));
            } else {
                scanned = Scanned::Unclear;
            }
        }
    }
    // A record without data is left over from something: not an item.
    let items: Vec<_> = records
        .into_iter()
        .filter_map(|(suffix, record)| Some((record, data.remove(&suffix)?)))
        .collect();
    let readers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(READERS);
    let mut rest = items.as_slice();
    let mut size = FIRST_BATCH;
    while !rest.is_empty() {
        if cancel.is_cancelled() {
            return Ok(Scanned::Cancelled);
        }
        let (batch, after) = rest.split_at(size.min(rest.len()));
        rest = after;
        size = BATCH;
        let read: Vec<Option<Found>> = std::thread::scope(|scope| {
            let parts: Vec<_> = batch
                .chunks(batch.len().div_ceil(readers))
                .map(|part| {
                    scope.spawn(move || {
                        part.iter()
                            .map(|(record, data)| found(record, data))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            parts
                .into_iter()
                .flat_map(|part| {
                    part.join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect()
        });
        let mut items = Vec::with_capacity(read.len());
        for (read, (record, _)) in read.into_iter().zip(batch) {
            match read {
                Some(found) => items.push(found),
                // Taken out of the bin meanwhile.
                None if std::fs::symlink_metadata(record)
                    .is_err_and(|error| error.kind() == io::ErrorKind::NotFound) => {}
                None => scanned = Scanned::Unclear,
            }
        }
        if !items.is_empty() {
            sink(items);
        }
    }
    Ok(scanned)
}

fn found(record: &Path, data: &std::fs::DirEntry) -> Option<Found> {
    let record = read_limited(record)?;
    Some(Found {
        data: data.path(),
        original: PathBuf::from(original_path(&record)?),
        deleted: deletion_time(&record),
        metadata: data.metadata().ok()?,
    })
}

/// The paths that reach the volumes named by `names`, each once: values of
/// `HKLM\SYSTEM\MountedDevices` (`\??\Volume{…}`) and keys of Explorer
/// (`{…}`). Other names are passed over.
fn volume_paths(names: impl Iterator<Item = String>) -> BTreeSet<PathBuf> {
    names
        .filter_map(|name| {
            let name = name.to_ascii_lowercase();
            let id = name.strip_prefix(r"\??\volume").unwrap_or(&name);
            (id.starts_with('{') && id.ends_with('}') && !id.contains('\\'))
                .then(|| PathBuf::from(format!(r"\\?\Volume{id}\")))
        })
        .collect()
}

/// Whether the bin folder `folder` holds an item that is not among `listed`,
/// the names of the data (`$R…`, in lower case) of the items read. A folder of
/// which the first item is listed has been read, so no more of it is looked at.
fn has_unlisted_items(folder: &Path, listed: &HashSet<String>) -> bool {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return false;
    };
    for name in entries.filter_map(|entry| entry.ok()?.file_name().into_string().ok()) {
        let Some(suffix) = name.strip_prefix("$R") else {
            continue;
        };
        if listed.contains(&name.to_lowercase()) {
            return false;
        }
        // Data without a record is no item.
        if folder.join(format!("$I{suffix}")).is_file() {
            return true;
        }
    }
    false
}

/// Whether the folder `path`, as the registry names it (with a variable at its
/// start, maybe), is on a server and has no drive letter.
fn on_server(path: &str, variable: impl Fn(&str) -> Option<String>) -> bool {
    let expanded = match path.strip_prefix('%').and_then(|rest| rest.split_once('%')) {
        Some((name, rest)) => variable(name).map(|value| value + rest),
        None => Some(path.to_owned()),
    };
    expanded.is_some_and(|path| {
        path.strip_prefix(r"\\")
            .is_some_and(|rest| !rest.starts_with(['?', '.']) || rest.starts_with(r"?\UNC\"))
    })
}

/// Whether the shell may list items that the bins of the drives do not hold:
/// those of a user folder redirected to a server, or of a volume that is only
/// mounted into a folder. `listed` are the names of the data of the items read
/// from the drives. Only the registry and local volumes are asked.
#[cfg(windows)]
pub(super) fn items_elsewhere(sid: &str, listed: &HashSet<String>) -> bool {
    folder_on_server() || volume_has_unlisted_items(sid, listed)
}

#[cfg(windows)]
fn folder_on_server() -> bool {
    ["User Shell Folders", "Shell Folders"].iter().any(|key| {
        let key = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\{key}");
        windows_registry::CURRENT_USER.open(key).is_ok_and(|key| {
            key.values().is_ok_and(|mut values| {
                values.any(|(_, value)| {
                    String::try_from(value)
                        .is_ok_and(|path| on_server(&path, |name| std::env::var(name).ok()))
                })
            })
        })
    })
}

/// Looks at every volume the system or Explorer knows, with a letter or not.
/// The paths the shell gives the items of a volume mounted into a folder cannot
/// be told here (that needs that folder), so it is only looked whether there
/// are any.
#[cfg(windows)]
fn volume_has_unlisted_items(sid: &str, listed: &HashSet<String>) -> bool {
    volume_paths(volume_names().into_iter())
        .iter()
        .any(|volume| {
            // FAT and exFAT have no folder for each user.
            let bin = volume.join("$Recycle.Bin");
            has_unlisted_items(&bin.join(sid), listed) || has_unlisted_items(&bin, listed)
        })
}

/// The names of volumes in the registry. The system remembers disks, not every
/// kind of them (virtual disks are missing); Explorer keeps a key for each
/// volume it used a bin of or saw mounted.
#[cfg(windows)]
fn volume_names() -> Vec<String> {
    use windows_registry::{CURRENT_USER, LOCAL_MACHINE};

    let mut names = Vec::new();
    if let Ok(values) = LOCAL_MACHINE
        .open(r"SYSTEM\MountedDevices")
        .and_then(|key| Ok(key.values()?.map(|(name, _)| name).collect::<Vec<_>>()))
    {
        names.extend(values);
    }
    for key in [r"BitBucket\Volume", "MountPoints2"] {
        let key = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\{key}");
        if let Ok(keys) = CURRENT_USER
            .open(key)
            .and_then(|key| Ok(key.keys()?.collect::<Vec<_>>()))
        {
            names.extend(keys);
        }
    }
    names
}

/// Where the bin of the user is on one drive.
#[cfg(windows)]
pub(super) struct Drive {
    pub root: PathBuf,
    pub folders: Vec<PathBuf>,
    pub remote: bool,
}

/// The bins of the drives, the network drives last: a server that does not
/// answer then holds up only its own items.
#[cfg(windows)]
pub(super) fn drives(sid: &str) -> Vec<Drive> {
    use winsafe::co;

    let mut drives: Vec<Drive> = ('A'..='Z')
        .filter_map(|letter| {
            let root = format!("{letter}:\\");
            let kind = winsafe::GetDriveType(Some(&root));
            // Nothing is recycled to a disc.
            if kind == co::DRIVE::NO_ROOT_DIR || kind == co::DRIVE::CDROM {
                return None;
            }
            let root = PathBuf::from(root);
            let remote = kind == co::DRIVE::REMOTE;
            let bin = bin_folder(&root);
            let mut folders = vec![bin.join(sid)];
            // FAT and exFAT know no owners: the items are directly in the bin.
            // (A server is not asked, which could take long.)
            if !remote && is_fat(&root) {
                folders.push(bin);
            }
            Some(Drive {
                root,
                folders,
                remote,
            })
        })
        .collect();
    drives.sort_by_key(|drive| drive.remote);
    drives
}

#[cfg(windows)]
fn is_fat(root: &Path) -> bool {
    let mut name = String::new();
    root.to_str().is_some_and(|root| {
        winsafe::GetVolumeInformation(Some(root), None, None, None, None, Some(&mut name)).is_ok()
    }) && (name.starts_with("FAT") || name == "exFAT")
}

/// `$Recycle.Bin` of the drive `root`, in the case the folder has there, which
/// ids are made of.
#[cfg(windows)]
fn bin_folder(root: &Path) -> PathBuf {
    let bin = root.join("$Recycle.Bin");
    bin.canonicalize()
        .ok()
        .and_then(|bin| Some(root.join(bin.file_name()?)))
        .unwrap_or(bin)
}

/// The names of the records in the bin folder `folder`; none where the folder
/// is not there yet.
fn record_names(folder: &Path) -> io::Result<HashSet<OsString>> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(error) => return Err(error),
    };
    let mut names = HashSet::new();
    for entry in entries {
        let name = entry?.file_name();
        if name.as_encoded_bytes().starts_with(b"$I") {
            names.insert(name);
        }
    }
    Ok(names)
}

/// The original path in a record: version 1 (Windows Vista to 8.1) has a path
/// of 260 units, version 2 says how long its path is. `None` for anything else.
fn original_path(record: &[u8]) -> Option<String> {
    let number = |at: usize| {
        let bytes = record.get(at..at.checked_add(8)?)?;
        Some(u64::from_le_bytes(bytes.try_into().ok()?))
    };
    let path = match number(0)? {
        1 => record.get(24..24 + 520)?,
        2 => {
            let units = u32::from_le_bytes(record.get(24..28)?.try_into().ok()?);
            let length = usize::try_from(units).ok()?.checked_mul(2)?;
            record.get(28..28_usize.checked_add(length)?)?
        }
        _ => return None,
    };
    let units: Vec<u16> = path
        .as_chunks::<2>()
        .0
        .iter()
        .map(|unit| u16::from_le_bytes(*unit))
        .take_while(|unit| *unit != 0)
        .collect();
    let path = String::from_utf16(&units).ok()?;
    (!path.is_empty()).then_some(path)
}

/// The time of the deletion in a record, in seconds since 1970; `-1` when it
/// holds none.
fn deletion_time(record: &[u8]) -> i64 {
    /// 1970 in the units of a record: 100 ns since 1601.
    const EPOCH: u64 = 116_444_736_000_000_000;
    record
        .get(16..24)
        .and_then(|bytes| Some(u64::from_le_bytes(bytes.try_into().ok()?)))
        .and_then(|time| time.checked_sub(EPOCH))
        .and_then(|time| i64::try_from(time / 10_000_000).ok())
        .unwrap_or(-1)
}

/// Whether `id` is the path of the data of an item in a bin of the user `sid`:
/// `X:\$Recycle.Bin\<sid>\$R…`, or `X:\$Recycle.Bin\$R…` on FAT and exFAT.
/// An id can come from a location somebody typed.
pub(super) fn in_bin(id: &str, sid: &str) -> bool {
    let parts: Vec<&str> = id.split('\\').collect();
    let (drive, bin, user, name) = match *parts.as_slice() {
        [drive, bin, name] => (drive, bin, None, name),
        [drive, bin, user, name] => (drive, bin, Some(user), name),
        _ => return false,
    };
    matches!(drive.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
        && bin.eq_ignore_ascii_case("$Recycle.Bin")
        && user.is_none_or(|user| user.eq_ignore_ascii_case(sid))
        && name.starts_with("$R")
        && !name.contains('/')
}

/// The original path and the time of the deletion of the item whose data is
/// `data`, from the record beside it.
pub(super) fn read_item(data: &Path) -> Option<(PathBuf, i64)> {
    let name = data.file_name()?.to_str()?.strip_prefix("$R")?;
    let record = record_bytes(&data.with_file_name(format!("$I{name}")))?;
    Some((
        PathBuf::from(original_path(&record)?),
        deletion_time(&record),
    ))
}

fn read_record(file: &Path) -> Option<String> {
    original_path(&record_bytes(file)?)
}

fn record_bytes(file: &Path) -> Option<Vec<u8>> {
    if !std::fs::symlink_metadata(file).ok()?.is_file() {
        return None;
    }
    read_limited(file)
}

/// The start of `file`, up to the length of the longest record.
fn read_limited(file: &Path) -> Option<Vec<u8>> {
    let mut record = Vec::new();
    std::fs::File::open(file)
        .ok()?
        .take(RECORD_LIMIT)
        .read_to_end(&mut record)
        .ok()?;
    Some(record)
}

/// The record (`$I…`) of an item that is about to be restored or deleted for
/// good. The shell's file operation takes only the data (`$R…`) out of the bin;
/// a record left behind is opened again by every listing.
pub(super) struct Record {
    file: PathBuf,
    data: PathBuf,
    bytes: Vec<u8>,
}

impl Record {
    /// The record beside `data`, the id of an item [`in_bin`] of the user;
    /// `None` when it has none that is a plain file.
    pub(super) fn of(data: &Path) -> Option<Self> {
        let name = data.file_name()?.to_str()?.strip_prefix("$R")?;
        let file = data.with_file_name(format!("$I{name}"));
        Some(Self {
            bytes: record_bytes(&file)?,
            data: data.to_path_buf(),
            file,
        })
    }

    /// Removes the record, after the item left the bin: only when its data is
    /// gone, and while the record is still the one read before. A failure is
    /// not told, as the item is where it should be.
    pub(super) fn remove_left_over(self) {
        let gone = std::fs::symlink_metadata(&self.data)
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
        if gone && record_bytes(&self.file).is_some_and(|bytes| bytes == self.bytes) {
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

/// What came to the bin, from [`Watch::arrived`].
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Arrived {
    /// The deleted paths, each with the data (`$R…`) of its item.
    Items(Vec<(PathBuf, PathBuf)>),
    /// It cannot be told from the records.
    Unclear,
}

/// One bin folder before a delete.
#[derive(Debug)]
struct Bin {
    folder: PathBuf,
    before: HashSet<OsString>,
}

/// The bins the deleted paths can go to, as they were before.
#[derive(Debug, Default)]
pub(super) struct Watch {
    bins: Vec<Bin>,
    /// The paths as the records would name them.
    expected: HashSet<PathBuf>,
}

impl Watch {
    /// Expects `path` to be recycled into `bin`; `None` when the folder cannot
    /// be read.
    pub(super) fn expect(&mut self, bin: &Path, path: PathBuf) -> Option<()> {
        if !self.bins.iter().any(|known| known.folder == bin) {
            self.bins.push(Bin {
                folder: bin.to_path_buf(),
                before: record_names(bin).ok()?,
            });
        }
        self.expected.insert(path);
        Some(())
    }

    /// Whether the item whose data is `data` was in a watched bin before.
    pub(super) fn was_there(&self, data: &Path) -> bool {
        let Some(name) = data
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("$R"))
        else {
            return false;
        };
        let record = OsString::from(format!("$I{name}"));
        self.bins.iter().any(|bin| {
            data.parent()
                .is_some_and(|folder| same_folder(folder, &bin.folder))
                && bin.before.contains(&record)
        })
    }

    /// Reads the records that were not there before.
    pub(super) fn arrived(&self) -> Arrived {
        // By original path; `None` once two new items have it.
        let mut found: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
        for bin in &self.bins {
            let Ok(names) = record_names(&bin.folder) else {
                return Arrived::Unclear;
            };
            for name in names.difference(&bin.before) {
                let Some(suffix) = name.to_str().and_then(|name| name.strip_prefix("$I")) else {
                    return Arrived::Unclear;
                };
                let Some(original) = read_record(&bin.folder.join(name)) else {
                    return Arrived::Unclear;
                };
                let original = PathBuf::from(original);
                // What another program recycled meanwhile is not ours.
                if !self.expected.contains(&original) {
                    continue;
                }
                let data = bin.folder.join(format!("$R{suffix}"));
                if std::fs::symlink_metadata(&data).is_err() {
                    return Arrived::Unclear;
                }
                found
                    .entry(original)
                    .and_modify(|data| *data = None)
                    .or_insert(Some(data));
            }
        }
        // A path that is gone and has no record went somewhere not watched.
        let lost = self
            .expected
            .iter()
            .any(|path| !found.contains_key(path) && std::fs::symlink_metadata(path).is_err());
        if lost {
            return Arrived::Unclear;
        }
        Arrived::Items(
            found
                .into_iter()
                .filter_map(|(original, data)| Some((original, data?)))
                .collect(),
        )
    }
}

/// Whether two spellings name one bin folder (the shell writes `$Recycle.Bin`
/// in the case it likes).
fn same_folder(left: &Path, right: &Path) -> bool {
    left.as_os_str().eq_ignore_ascii_case(right.as_os_str())
}

/// Notes the records before `sources` are recycled; the result tells afterwards
/// which items appeared, as `(original path, location in the trash)`. `None`
/// when the bins cannot be told. The id of an item is the path of its data, as
/// the listing of the shell names it.
#[cfg(windows)]
pub(super) fn watch(sources: &[PathBuf]) -> Option<TrashArrivals> {
    use std::path::{Component, Prefix};

    let sid = user_sid()?;
    let mut watch = Watch::default();
    // By folder of the sources: its real path and the bin of its drive.
    let mut places: HashMap<&Path, Option<(PathBuf, PathBuf)>> = HashMap::new();
    for source in sources {
        let (parent, name) = (source.parent()?, source.file_name()?);
        let place = places.entry(parent).or_insert_with(|| {
            // Junctions and substituted drives resolve to where the item is.
            let real = parent.canonicalize().ok()?;
            let mut components = real.components();
            let Some(Component::Prefix(prefix)) = components.next() else {
                return None;
            };
            let Prefix::VerbatimDisk(letter) = prefix.kind() else {
                return None;
            };
            let root = PathBuf::from(format!("{}:\\", char::from(letter).to_ascii_uppercase()));
            let folder: PathBuf = root.join(components.skip(1).collect::<PathBuf>());
            Some((folder, bin_folder(&root).join(&sid)))
        });
        let (folder, bin) = place.as_ref()?;
        watch.expect(bin, folder.join(name))?;
    }
    Some(Box::new(move || match watch.arrived() {
        Arrived::Items(items) => items
            .into_iter()
            .filter_map(|(original, data)| Some((original, item_location(data.to_str()?, &[]))))
            .collect(),
        Arrived::Unclear => SystemTrash
            .list()
            .unwrap_or_default()
            .into_iter()
            .filter(|item| !watch.was_there(Path::new(&item.id)))
            .map(|item| (item.original_path, item_location(&item.id, &[])))
            .collect(),
    }))
}

/// The SID of the user lcmd runs as, which names their folder in a bin.
#[cfg(windows)]
pub(super) fn user_sid() -> Option<String> {
    use winsafe::{ConvertSidToStringSid, HACCESSTOKEN, TokenInfo, co};

    let token = HACCESSTOKEN::GetCurrentProcessToken();
    let TokenInfo::User(user) = token
        .GetTokenInformation(co::TOKEN_INFORMATION_CLASS::User)
        .ok()?
    else {
        return None;
    };
    ConvertSidToStringSid(user.User.Sid()?).ok()
}

#[cfg(test)]
mod tests;
