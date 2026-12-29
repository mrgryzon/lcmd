//! The records of the Windows Recycle Bin: finding what a move to it made in
//! time that does not grow with the bin.
//!
//! Each drive has `$Recycle.Bin\<SID of the user>`. A recycled item is
//! `$R<name>` there, with its record `$I<name>`: the original path, the size and
//! the time of the deletion. So [`Watch`] notes the names of the records before
//! the move and reads afterwards only those that were not there: an item that
//! was in the bin before is never looked at.
//!
//! Records are data other programs can write: a record is read up to a limit,
//! only from a plain file, and counts only for exactly the path that was
//! deleted. Whatever cannot be told for sure is [`Arrived::Unclear`], and the
//! caller lists the bin instead.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

#[cfg(windows)]
use super::{SystemTrash, TrashBackend, item_location};
#[cfg(windows)]
use crate::vfs::TrashArrivals;

/// The longest record: a header and a path of 32 767 UTF-16 units with its end.
const RECORD_LIMIT: u64 = 28 + 2 * 32_768;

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
/// `X:\$Recycle.Bin\<sid>\$R…`. An id can come from a location somebody typed.
pub(super) fn in_bin(id: &str, sid: &str) -> bool {
    let parts: Vec<&str> = id.split('\\').collect();
    let &[drive, bin, user, name] = parts.as_slice() else {
        return false;
    };
    matches!(drive.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
        && bin.eq_ignore_ascii_case("$Recycle.Bin")
        && user.eq_ignore_ascii_case(sid)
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
            let bin = root.join("$Recycle.Bin");
            // The case the folder has on this drive, which ids are made of.
            let bin = bin
                .canonicalize()
                .ok()
                .and_then(|bin| {
                    let name = bin.file_name()?.to_owned();
                    Some(root.join(name))
                })
                .unwrap_or(bin);
            Some((folder, bin.join(&sid)))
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
