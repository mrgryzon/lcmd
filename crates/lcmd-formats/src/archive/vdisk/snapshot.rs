//! Internal snapshots of disk images (QCOW2): earlier states of the disk kept
//! inside the image, each with its own block table, shown read-only next to
//! the current state.
//!
//! A container whose image holds snapshots gives its disk an
//! [`InternalSnapshots`] ([`super::Disk::with_snapshots`]): it lists the
//! snapshots when asked ([`super::Disk::snapshots`], read from the image then,
//! not when the disk is opened) and opens the map of one
//! ([`super::Disk::snapshot`]): a read-only disk that shares everything else
//! with the current one (its parent chain, its external files, its
//! decryption), so a snapshot's unallocated ranges read through the backing
//! chain as the current state's do.
//!
//! Folder names ([`folder_names`]): `<name> (<date>)` with the snapshot's
//! name made safe for a path component (no `/`, `\`, `:`, NUL or control
//! characters; not empty, `.` or `..`; at most [`MAX_NAME_CHARS`]
//! characters), the ID when the name is empty, and the date in UTC as
//! `YYYY-MM-DD HH.MM.SS` (no `:`, which a path component in an archive
//! cannot hold). Names that repeat get ` (2)`, ` (3)` … appended.
use std::fmt;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::i18n::{Fill, gettext};
use crate::vfs::ReadSeek;

use super::DiskError;
use super::device::BlockMap;

/// Most characters of a snapshot name (or ID) kept in a folder name.
pub const MAX_NAME_CHARS: usize = 120;

/// An internal snapshot as the image lists it. Names are the image's own
/// (decoded lossily, at most a few hundred bytes); [`folder_names`] makes
/// them safe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InternalSnapshot {
    /// The snapshot's ID (QCOW2: a number, as text).
    pub id: String,
    /// The snapshot's name (QCOW2: the tag `qemu-img snapshot -c` gives).
    pub name: String,
    /// When it was taken, if the image says.
    pub date: Option<SystemTime>,
    /// The size of the disk in this snapshot.
    pub size: u64,
    /// Where the container finds the snapshot's block table again (QCOW2:
    /// the L1 table's offset and its number of entries, as stored).
    pub table: (u64, u64),
}

/// The snapshots of a disk image: the container's hook.
pub trait InternalSnapshots: Send + Sync + fmt::Debug {
    /// The snapshots of the image `image` (its file 0), in table order, or
    /// why their table cannot be read (a refusal with the items that are
    /// wrong).
    fn list(&self, image: &mut dyn ReadSeek) -> Result<Vec<InternalSnapshot>, DiskError>;

    /// The map of `snapshot` (from [`InternalSnapshots::list`]), its table
    /// checked against the image `image`.
    fn open(
        &self,
        snapshot: &InternalSnapshot,
        image: &mut dyn ReadSeek,
    ) -> Result<Arc<dyn BlockMap>, DiskError>;
}

/// `text` as part of a folder name: control characters, NUL, `/`, `\` and
/// `:` become `_`, surrounding white space goes, at most
/// [`MAX_NAME_CHARS`] characters.
fn safe_part(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':') {
                '_'
            } else {
                c
            }
        })
        .take(MAX_NAME_CHARS)
        .collect();
    cleaned.trim().to_owned()
}

/// `time` in UTC as `YYYY-MM-DD HH.MM.SS`.
fn date_text(time: SystemTime) -> String {
    let seconds = time.duration_since(UNIX_EPOCH).map_or(0, |after| {
        i64::try_from(after.as_secs()).unwrap_or(i64::MAX)
    });
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (year, month, day) = lcmd_vfs::time::civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}.{:02}.{:02}",
        day_seconds / 3600,
        day_seconds % 3600 / 60,
        day_seconds % 60
    )
}

/// The folder name of `snapshot` before duplicates are told apart.
fn folder_name(snapshot: &InternalSnapshot) -> String {
    let mut name = safe_part(&snapshot.name);
    if name.is_empty() {
        let id = safe_part(&snapshot.id);
        name = if id.is_empty() {
            // Translators: the folder of an internal snapshot of a disk image
            // that has neither a name nor an ID.
            gettext("Snapshot")
        } else {
            // Translators: the folder of an internal snapshot of a disk image
            // without a name; {id} is its ID, usually a number.
            gettext("Snapshot {id}").fill(&[("id", &id)])
        };
    }
    if name == "." || name == ".." {
        name = name.replace('.', "_");
    }
    match snapshot.date {
        // Translators: the folder of an internal snapshot of a disk image:
        // {name} is the snapshot's name, {date} when it was taken (UTC,
        // e.g. "2024-01-02 03.04.05").
        Some(date) => {
            gettext("{name} ({date})").fill(&[("name", &name), ("date", &date_text(date))])
        }
        None => name,
    }
}

/// The folder names of `snapshots` (in order): unique, each a safe path
/// component (see the module documentation).
pub fn folder_names(snapshots: &[InternalSnapshot]) -> Vec<String> {
    let mut names: Vec<String> = Vec::with_capacity(snapshots.len());
    let mut taken = std::collections::HashSet::new();
    for snapshot in snapshots {
        let base = folder_name(snapshot);
        let mut name = base.clone();
        // One of the first `snapshots.len() + 1` candidates is free.
        let mut number = 2;
        while !taken.insert(name.to_lowercase()) {
            name = format!("{base} ({number})");
            number += 1;
        }
        names.push(name);
    }
    names
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn snapshot(id: &str, name: &str, date: Option<u64>) -> InternalSnapshot {
        InternalSnapshot {
            id: id.into(),
            name: name.into(),
            date: date.map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds)),
            size: 0,
            table: (0, 0),
        }
    }

    #[test]
    fn folder_names_are_safe_and_unique() {
        // 2024-01-02 03:04:05 UTC.
        let date = Some(1_704_164_645);
        let names = folder_names(&[
            snapshot("1", "first", date),
            snapshot("2", "second: a/b\\c", date),
            snapshot("3", "first", date),
            snapshot("4", "", None),
            snapshot("", "", None),
            snapshot("6", "..", None),
            snapshot("7", ".", None),
            snapshot("8", "a\0b\u{7}c\nd", None),
            snapshot("9", "  padded  ", None),
            snapshot("10", "First", date),
            snapshot("11", &"x".repeat(1000), None),
            snapshot("12", "/", None),
        ]);
        assert_eq!(
            names[..10],
            [
                "first (2024-01-02 03.04.05)",
                "second_ a_b_c (2024-01-02 03.04.05)",
                "first (2024-01-02 03.04.05) (2)",
                "Snapshot 4",
                "Snapshot",
                "__",
                "_",
                "a_b_c_d",
                "padded",
                "First (2024-01-02 03.04.05) (3)",
            ]
        );
        assert_eq!(names[10], "x".repeat(MAX_NAME_CHARS));
        assert_eq!(names[11], "_ (2)");
        for name in &names {
            assert!(crate::archive::safe_path(name.as_bytes()).is_ok(), "{name}");
            assert!(!name.contains('/') && name != "." && name != "..");
        }
    }

    #[test]
    fn many_duplicates_stay_unique() {
        let all: Vec<InternalSnapshot> = (0..300)
            .map(|id| snapshot(&id.to_string(), "same", None))
            .collect();
        let names = folder_names(&all);
        let unique: std::collections::HashSet<&String> = names.iter().collect();
        assert_eq!(unique.len(), all.len());
        assert_eq!(names[0], "same");
        assert_eq!(names[299], "same (300)");
    }

    #[test]
    fn dates_before_the_epoch_are_the_epoch() {
        let mut early = snapshot("1", "old", None);
        early.date = UNIX_EPOCH.checked_sub(Duration::from_secs(10));
        assert_eq!(folder_names(&[early]), ["old (1970-01-01 00.00.00)"]);
    }
}
