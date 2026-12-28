//! A writer for exFAT volumes in a [`Region`] of any `Read + Write + Seek` (a
//! bare exFAT volume image, a partition of a disk image).
//!
//! [`ExFatWriter::open`] checks the volume as the reader does and then refuses
//! volumes that are unsafe or unsupported to change ([`UnsafeVolume`]): the
//! `VolumeDirty` or `MediaFailure` flag, a revision other than 1.00, a main
//! boot region that is damaged or differs from its backup, a
//! missing or damaged up-case table or allocation bitmap, directory entries
//! this writer does not know, and cluster chains that loop, are cross-linked,
//! hold a free, bad or out-of-range cluster, are shorter than their file, or
//! use a cluster the allocation bitmap says is free. To find those it reads the
//! bitmap, the up-case table and every folder once, and follows every cluster
//! chain, bounded by [`Limits`] and stoppable with a [`CancelToken`].
//!
//! Operations work on `/`-separated paths inside the volume, matched without
//! regard to case (with the volume's up-case table): [`ExFatWriter::create_dir`],
//! [`ExFatWriter::write_file`] (new or overwritten, streamed from a `Read`),
//! [`ExFatWriter::remove_file`], [`ExFatWriter::remove_dir`] (empty folders
//! only), [`ExFatWriter::rename`] (also moves within the volume; exFAT has no
//! `..` entries to fix), [`ExFatWriter::set_times`] and
//! [`ExFatWriter::set_attributes`]. Each operation either completes or fails
//! with a typed [`ExFatWriteError`]; checks that can fail (names, collisions,
//! space, depth) run before anything is written.
//!
//! # Allocation
//!
//! The allocation bitmap is the source of truth for free clusters (it is kept
//! in memory and written back in blocks). A file is written to consecutive
//! clusters with the `NoFatChain` flag when it fits in one free run (the run
//! is looked for with the size, when known, as Windows does), its FAT entries
//! untouched; when it must grow past a used cluster it becomes a FAT chain (the
//! FAT entries of the clusters it has are written first). New folders take one
//! cluster (`NoFatChain`), grow the same way and are zeroed before use; their
//! `DataLength` and `ValidDataLength` are the bytes of their clusters. The root
//! folder is always a FAT chain. `ValidDataLength` is the written length (no
//! sparse tail). Clusters a chain holds past its `DataLength` (an interrupted
//! folder growth) are ignored: they count as lost.
//!
//! # Crash safety
//!
//! Writes reach the device in an order that leaves at worst lost clusters
//! (marked in the bitmap but not referenced, which `fsck.exfat` reclaims):
//!
//! 1. file data and new folder clusters (zeroed) first;
//! 2. then the allocation bitmap, then the FAT chains (a folder's new cluster is
//!    zeroed and allocated before it is linked);
//! 3. then the entry set (its secondary entries first, the File entry, whose
//!    in-use bit makes the set visible, last; an end-of-folder marker the set
//!    passes is moved behind it before); a folder's grown size is written after
//!    its chain;
//! 4. deleting clears the in-use bits of the entry set first (the File entry
//!    first; Stream Extension and File Name entries an interruption leaves in
//!    use without their File entry are skipped, as the reader skips them, and
//!    their slots reused) and frees the clusters in the bitmap afterwards; overwriting a file
//!    writes the new data to new clusters, points the entry set at them, and
//!    only then frees the old clusters (so it needs room for both); renaming and
//!    moving delete the old entry set before writing the new one (an
//!    interruption loses the entry's clusters rather than giving them two
//!    owners).
//!
//! Changes to an existing entry set (times, attributes, a file's new data, a
//! folder's size) rewrite its entries in one write: its checksum lies in the
//! File entry, its sizes in the next one, and both share a sector unless the
//! set starts in the last entry of a sector.
//!
//! `VolumeDirty` is never set: unlike Windows, which sets it while it changes a
//! volume, this writer relies on the order above, so an interrupted operation
//! leaves a volume that every reader can read and `fsck.exfat` only reports
//! lost clusters on. `PercentInUse` in the main boot sector is kept up to date
//! at the end of every operation that changes the free clusters (it lies
//! outside the boot region checksum, and the backup boot sector keeps the
//! value it has, as in Windows); a volume that says "not available" (0xFF)
//! keeps saying so. The order is the order of writes to the device: durability
//! across power loss needs the caller to sync the underlying file.
//!
//! # `TexFAT`: two FATs and two allocation bitmaps
//!
//! A volume with `NumberOfFats` = 2 holds a second FAT and a second allocation
//! bitmap (the root folder has two Allocation Bitmap entries, told apart by the
//! `BitmapIdentifier` bit of their flags). The `ActiveFat` bit of the volume
//! flags selects the FAT and the bitmap in use; the specification
//! (`VolumeFlags`, `ActiveFat` field) says implementations "shall consider the
//! inactive FAT and Allocation Bitmap as stale" and that only `TexFAT`-aware
//! implementations switch the active ones. It does not describe `TexFAT`'s
//! transactions, so `ActiveFat` is not a commit point here: this writer never
//! switches it (nor touches the volume flags), reads and checks only the
//! active copy, and keeps the inactive copy equal to it:
//!
//! - every write-back of the FAT or the bitmap writes the changed blocks to the
//!   active copy first and then the same blocks to the inactive copy, before
//!   the next step of the order above (so no directory entry is written while
//!   the copies differ);
//! - each copy therefore goes through the same states as the active one, one
//!   step behind at most, and the order above makes every such state safe:
//!   after an interruption at any write, each copy, read as the active one,
//!   describes the directory tree with at worst lost clusters;
//! - when the copies differ as the writer opens the volume (an implementation
//!   that keeps only the active copy, as the Linux driver does with the
//!   bitmap), the first write-back copies the active FAT and bitmap over the
//!   inactive ones before anything else. The inactive copy is stale until
//!   then, as the specification allows;
//! - a volume whose second copy is active, changed by such an implementation
//!   (the Linux driver writes both FATs but only the first bitmap), has an
//!   active bitmap that marks clusters of files as free while the inactive
//!   one describes them: it is refused as
//!   [`UnsafeVolume::StaleActiveBitmap`] (not as damaged, and without
//!   suggesting `fsck.exfat`, which checks no volume with two FATs).
//!
//! `TexFAT` padding entries (benign, their content undefined by the
//! specification) are kept where they are, in any folder.
//!
//! # Names
//!
//! Names are checked ([`NameError`]): not empty, `.` or `..`, no control
//! characters or `" * / : < > ? \ |`, at most 255 UTF-16 units. The name hash
//! of the Stream Extension and the collision check use the volume's up-case
//! table ([`Upcase::same_name`], also used when lcmd looks names up), so names
//! differing only in case collide as they do in Windows. A table that does
//! not map every unit is replaced by the standard one, as the Linux driver
//! does; a missing table, or one that fails its checksum, refuses the volume.
//!
//! # Times
//!
//! Times are written as Windows writes them: the local wall clock time with
//! the 10 ms increment and the UTC offset of the local zone (with its valid
//! bit; the application installs the offset with `set_local_utc_offset`, UTC
//! without one, as in tests). Every time comes from a parameter, never the
//! clock, so results are deterministic.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::time::SystemTime;

use crate::time::exfat_local_fields;
use crate::vfs::CancelToken;

use super::{
    ATTR_ARCHIVE, ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_READ_ONLY, ATTR_SYSTEM, BOOT_REGION_SECTORS,
    ENTRY, EntrySet, ExFatEntry, ExFatError, ExFatVolume, FLAG_MEDIA_FAILURE, FLAG_VOLUME_DIRTY,
    Geometry, IN_USE, Limits, MAX_DIR_BYTES, MAX_NAME_UNITS, MAX_PATH_BYTES, NAME_UNITS_PER_ENTRY,
    Region, SECONDARY, STREAM_ALLOCATION_POSSIBLE, STREAM_NO_FAT_CHAIN, TYPE_BITMAP, TYPE_FILE,
    TYPE_LABEL, TYPE_NAME, TYPE_STREAM, TYPE_UPCASE, Visited, read_at, u16_at, u32_at, u64_at,
};

pub use super::upcase::Upcase;
use super::upcase::{MAX_TABLE_BYTES as MAX_UPCASE_BYTES, table_checksum};

/// The attribute bits [`ExFatWriter::set_attributes`] changes.
pub const ATTR_CHANGEABLE: u16 = ATTR_READ_ONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_ARCHIVE;
/// The FAT value that ends a chain.
const END_OF_CHAIN: u32 = 0xFFFF_FFFF;
/// Blocks of the FAT kept in memory (of [`FAT_BLOCK`] bytes) before they are
/// written back and dropped.
const FAT_CACHE_BLOCKS: usize = 256;
const FAT_BLOCK: u64 = 4096;
/// Largest allocation bitmap this writer keeps in memory (512 Mi clusters).
const MAX_BITMAP_BYTES: u64 = 64 << 20;
/// Byte of the boot sector holding `PercentInUse`.
const PERCENT_IN_USE: u64 = 112;
/// The only file system revision written (1.00).
const REVISION: u16 = 0x0100;
/// Benign primary entries of the root folder that are kept as they are:
/// the volume GUID and `TexFAT` padding.
const TYPE_GUID: u8 = 0xA0;
const TYPE_PADDING: u8 = 0xA1;

/// Why a volume is not safe (or not supported) to write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UnsafeVolume {
    #[error("{}", crate::i18n::gettext("the volume was not cleanly unmounted"))]
    Dirty,
    #[error("{}", crate::i18n::gettext("the volume has recorded media failures"))]
    MediaFailure,
    #[error("{}", crate::i18n::gettext("the exFAT revision is not 1.00"))]
    Revision,
    #[error(
        "{}",
        crate::i18n::gettext("the boot region is damaged or differs from its backup")
    )]
    BootRegion,
    #[error("{}", crate::i18n::gettext("the up-case table is missing or damaged"))]
    UpcaseTable,
    #[error(
        "{}",
        crate::i18n::gettext("the allocation bitmap is missing or damaged")
    )]
    Bitmap,
    #[error(
        "{}",
        crate::i18n::gettext("the allocation bitmap marks clusters of files as free")
    )]
    BitmapMismatch,
    /// `TexFAT`: the active bitmap marks clusters of files as free, but the
    /// inactive one describes the files ([`ExFatWriter::new`]).
    #[error(
        "{}",
        crate::i18n::gettext("the active allocation bitmap of the TexFAT volume is out of date")
    )]
    StaleActiveBitmap,
    #[error(
        "{}",
        crate::i18n::gettext("the volume holds directory entries this writer does not know")
    )]
    UnknownEntries,
    #[error("{}", crate::i18n::gettext("two files or folders share clusters"))]
    CrossLinked,
    #[error("{}", crate::i18n::gettext("a cluster chain loops"))]
    ChainLoop,
    #[error(
        "{}",
        crate::i18n::gettext("a cluster chain holds a free, bad or invalid cluster")
    )]
    InvalidChain,
    #[error("{}", crate::i18n::gettext("a file is larger than its cluster chain"))]
    ChainTooShort,
    #[error("{}", crate::i18n::gettext("the volume is too large to change"))]
    TooLarge,
}

impl UnsafeVolume {
    /// Why the volume stays read-only, for the user (a message id, sentence
    /// case: pass it through `gettext`).
    pub fn message(self) -> &'static str {
        match self {
            Self::Dirty => crate::n_!(
                "The exFAT volume was not cleanly unmounted; run fsck.exfat on the image"
            ),
            Self::MediaFailure => crate::n_!(
                "The exFAT volume has recorded media failures; run fsck.exfat on the image"
            ),
            Self::Revision => crate::n_!("This exFAT version cannot be changed"),
            Self::BootRegion => crate::n_!(
                "The exFAT boot region is damaged or differs from its backup; run fsck.exfat on the image"
            ),
            Self::UpcaseTable => crate::n_!(
                "The exFAT up-case table is missing or damaged; run fsck.exfat on the image"
            ),
            Self::Bitmap | Self::BitmapMismatch => {
                crate::n_!("The exFAT allocation bitmap is damaged; run fsck.exfat on the image")
            }
            // fsck.exfat checks no volume with two FATs: not suggested.
            Self::StaleActiveBitmap => crate::n_!(
                // Translators: TexFAT is the name of the exFAT variant with two FATs (file allocation tables); lcmd is the program's name.
                "This exFAT volume has two FATs (TexFAT), and its active allocation bitmap is out of date: a system that uses only the first one, such as Linux, has changed the volume. lcmd does not change such volumes"
            ),
            Self::UnknownEntries => {
                crate::n_!("The exFAT volume holds entries lcmd cannot change")
            }
            Self::CrossLinked | Self::ChainLoop | Self::InvalidChain | Self::ChainTooShort => {
                crate::n_!(
                    "The exFAT volume has damaged cluster chains; run fsck.exfat on the image"
                )
            }
            Self::TooLarge => crate::n_!("The exFAT volume is too large to change"),
        }
    }
}

/// Why a name cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    #[error("{}", crate::i18n::gettext("the name is empty"))]
    Empty,
    #[error("{}", crate::i18n::gettext("\".\" and \"..\" are not names"))]
    Dots,
    #[error("{}", crate::i18n::gettext("the name is longer than 255 characters"))]
    TooLong,
    #[error("exFAT names cannot contain {0:?}")]
    Character(char),
}

/// Why writing to an exFAT volume failed.
#[derive(Debug, thiserror::Error)]
pub enum ExFatWriteError {
    /// Reading or writing the image failed.
    #[error("{0}")]
    Io(#[from] io::Error),
    /// Reading the data to store failed (the `Read` given to
    /// [`ExFatWriter::write_file`]).
    #[error("{0}")]
    Source(io::Error),
    /// The volume is malformed or exceeds a limit; the text says how.
    #[error("{}", crate::i18n::gettext(.0))]
    Invalid(&'static str),
    #[error("the exFAT volume cannot be written safely: {0}")]
    Unsafe(UnsafeVolume),
    #[error("no such file or folder: {0}")]
    NotFound(String),
    #[error("a file or folder with this name exists: {0}")]
    AlreadyExists(String),
    #[error("not a folder: {0}")]
    NotADirectory(String),
    #[error("is a folder: {0}")]
    IsADirectory(String),
    #[error("the folder is not empty: {0}")]
    DirectoryNotEmpty(String),
    /// The path names the root folder, which has no directory entry.
    #[error(
        "{}",
        crate::i18n::gettext("the root folder cannot be changed this way")
    )]
    Root,
    #[error("invalid name {name:?}: {reason}")]
    InvalidName { name: String, reason: NameError },
    #[error("the path is too long: {0}")]
    PathTooLong(String),
    #[error("folders nest too deeply: {0}")]
    PathTooDeep(String),
    /// A folder would exceed [`MAX_DIR_BYTES`].
    #[error("{}", crate::i18n::gettext("the folder is full"))]
    DirectoryFull,
    #[error("not enough free space on the exFAT volume ({available} bytes free)")]
    NoSpace { available: u64 },
    #[error("{}", crate::i18n::gettext("a folder cannot be moved into itself"))]
    MoveIntoItself,
    #[error("{}", crate::i18n::gettext("disk image writing cancelled"))]
    Cancelled,
}

impl From<ExFatError> for ExFatWriteError {
    fn from(error: ExFatError) -> Self {
        match error {
            ExFatError::Io(error) => Self::Io(error),
            ExFatError::Invalid(reason) => Self::Invalid(reason),
            ExFatError::Cancelled => Self::Cancelled,
        }
    }
}

type Result<T, E = ExFatWriteError> = std::result::Result<T, E>;

fn unsafe_volume(reason: UnsafeVolume) -> ExFatWriteError {
    ExFatWriteError::Unsafe(reason)
}

/// How clusters are used, as [`ExFatWriter::check`] counted them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    /// Free in the allocation bitmap.
    pub free: u32,
    /// Held by the bitmap, the up-case table, a folder or a file reachable from
    /// the root.
    pub used: u32,
    /// Allocated in the bitmap but held by nothing.
    pub lost: u32,
}

/// Options of [`ExFatWriter::write_file`].
#[derive(Clone, Copy, Debug)]
pub struct FileOptions {
    /// The creation and access time of a new file, and its modification time
    /// unless `modified` is given.
    pub now: SystemTime,
    pub modified: Option<SystemTime>,
    /// Replace an existing file (never a folder); otherwise an existing name is
    /// [`ExFatWriteError::AlreadyExists`].
    pub overwrite: bool,
}

impl FileOptions {
    pub fn new(now: SystemTime) -> Self {
        Self {
            now,
            modified: None,
            overwrite: false,
        }
    }
}

/// Times [`ExFatWriter::set_times`] sets; `None` keeps a time.
#[derive(Clone, Copy, Debug, Default)]
pub struct EntryTimes {
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
}

/// Checks `name` as an exFAT file name.
pub fn check_name(name: &str) -> Result<(), NameError> {
    if name.is_empty() {
        return Err(NameError::Empty);
    }
    if name == "." || name == ".." {
        return Err(NameError::Dots);
    }
    if name.encode_utf16().count() > MAX_NAME_UNITS {
        return Err(NameError::TooLong);
    }
    if let Some(c) = name
        .chars()
        .find(|&c| u32::from(c) < 0x20 || "\"*/:<>?\\|".contains(c))
    {
        return Err(NameError::Character(c));
    }
    Ok(())
}

fn set_u16(entry: &mut [u8], at: usize, value: u16) {
    entry[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn set_u32(entry: &mut [u8], at: usize, value: u32) {
    entry[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn set_u64(entry: &mut [u8], at: usize, value: u64) {
    entry[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

/// Sets the timestamp at `at` of a File entry, with its 10 ms increment at
/// `ten_ms` (if any) and its UTC offset at `offset`.
fn set_time(file: &mut [u8], time: SystemTime, at: usize, ten_ms: Option<usize>, offset: usize) {
    let (timestamp, hundredths, utc_offset) = exfat_local_fields(time);
    set_u32(file, at, timestamp);
    if let Some(ten_ms) = ten_ms {
        file[ten_ms] = hundredths;
    }
    file[offset] = utc_offset;
}

fn set_created(file: &mut [u8], time: SystemTime) {
    set_time(file, time, 8, Some(20), 22);
}

fn set_modified(file: &mut [u8], time: SystemTime) {
    set_time(file, time, 12, Some(21), 23);
}

fn set_accessed(file: &mut [u8], time: SystemTime) {
    set_time(file, time, 16, None, 24);
}

/// Where the data of a file or folder lies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Data {
    /// The first cluster (0: none).
    first: u32,
    contiguous: bool,
    /// `DataLength`.
    size: u64,
    /// `ValidDataLength`.
    valid: u64,
}

impl Data {
    fn of(stream: &[u8]) -> Self {
        let flags = stream[1];
        let size = u64_at(stream, 24);
        if flags & STREAM_ALLOCATION_POSSIBLE == 0 || size == 0 {
            return Self::default();
        }
        Self {
            first: u32_at(stream, 20),
            contiguous: flags & STREAM_NO_FAT_CHAIN != 0,
            size,
            valid: u64_at(stream, 8),
        }
    }

    fn store(self, stream: &mut [u8]) {
        let mut flags = STREAM_ALLOCATION_POSSIBLE;
        if self.contiguous && self.first != 0 {
            flags |= STREAM_NO_FAT_CHAIN;
        }
        stream[1] = flags;
        set_u64(stream, 8, self.valid);
        set_u32(stream, 20, self.first);
        set_u64(stream, 24, self.size);
    }
}

/// A file entry set as stored: the File entry, the Stream Extension and the
/// File Name entries.
type RawSet = Vec<[u8; ENTRY]>;

/// Builds the entry set of `units` (a checked name) with `file` as the File
/// entry (attributes and times set) and `data`.
fn build_set(upcase: &Upcase, units: &[u16], mut file: [u8; ENTRY], data: Data) -> RawSet {
    let names = units.len().div_ceil(NAME_UNITS_PER_ENTRY);
    file[0] = TYPE_FILE;
    // At most 18 secondary entries.
    file[1] = u8::try_from(1 + names).unwrap_or(0);
    let mut stream = [0_u8; ENTRY];
    stream[0] = TYPE_STREAM;
    stream[3] = u8::try_from(units.len()).unwrap_or(0);
    set_u16(&mut stream, 4, upcase.name_hash(units));
    data.store(&mut stream);
    let mut set = vec![file, stream];
    for piece in units.chunks(NAME_UNITS_PER_ENTRY) {
        let mut entry = [0_u8; ENTRY];
        entry[0] = TYPE_NAME;
        for (index, unit) in piece.iter().enumerate() {
            set_u16(&mut entry, 2 + index * 2, *unit);
        }
        set.push(entry);
    }
    seal(&mut set);
    set
}

/// Writes the checksum of `set` into its File entry.
fn seal(set: &mut RawSet) {
    let bytes: Vec<u8> = set.iter().flatten().copied().collect();
    let checksum = super::set_checksum(&bytes);
    set_u16(&mut set[0], 2, checksum);
}

/// A file or folder entry of a listing.
#[derive(Clone, Debug)]
struct Item {
    name: String,
    /// The name in upper case (for matching).
    upper: Vec<u16>,
    raw: RawSet,
    /// The slot of the File entry.
    slot: usize,
}

impl Item {
    fn attributes(&self) -> u16 {
        u16_at(&self.raw[0], 4)
    }

    fn is_dir(&self) -> bool {
        self.attributes() & ATTR_DIRECTORY != 0
    }

    fn data(&self) -> Data {
        Data::of(&self.raw[1])
    }

    fn last_slot(&self) -> usize {
        self.slot + self.raw.len() - 1
    }
}

/// Where a folder's entries are.
#[derive(Clone, Debug)]
struct Dir {
    data: Data,
    /// The root folder (a FAT chain, its size that of its chain).
    root: bool,
    /// The entry set of the folder in its parent, and where each of its
    /// entries lies (none for the root).
    entry: Option<(RawSet, Vec<u64>)>,
}

/// The slots of one folder.
struct Listing {
    dir: Dir,
    /// The clusters holding its `DataLength` bytes.
    clusters: Vec<u32>,
    /// Slots in all.
    slots: usize,
    /// Whether each slot before `end` is in use.
    used: Vec<bool>,
    /// The end marker (a slot of type 0), or `slots`.
    end: usize,
    items: Vec<Item>,
    /// Root only: the allocation bitmap entries (first cluster, length,
    /// `BitmapFlags`) and the up-case table entry.
    bitmaps: Vec<(u32, u64, u8)>,
    upcase: Option<(u32, u64, u32)>,
}

impl Listing {
    fn is_free(&self, slot: usize, also_free: Option<(usize, usize)>) -> bool {
        slot >= self.end
            || !self.used[slot]
            || also_free.is_some_and(|(start, end)| (start..=end).contains(&slot))
    }

    /// The first run of `count` free slots.
    fn free_run(&self, count: usize, also_free: Option<(usize, usize)>) -> Option<usize> {
        let mut run = 0;
        for slot in 0..self.slots {
            if self.is_free(slot, also_free) {
                run += 1;
                if run == count {
                    return Some(slot + 1 - count);
                }
            } else {
                run = 0;
            }
        }
        None
    }

    /// Free slots at the end.
    fn trailing_free(&self, also_free: Option<(usize, usize)>) -> usize {
        (0..self.slots)
            .rev()
            .take_while(|&slot| self.is_free(slot, also_free))
            .count()
    }

    /// The item whose name is `upper` (in upper case).
    fn find(&self, upper: &[u16]) -> Option<usize> {
        self.items.iter().position(|item| item.upper == upper)
    }
}

/// A resolved folder.
struct Folder {
    dir: Dir,
    /// Its path as stored, `""` for the root.
    path: String,
    /// Path components.
    depth: usize,
    /// The first clusters of the folders from the root down to this one.
    chain_of_folders: Vec<u32>,
}

/// Splits a path into components (`""` and `/` are the root). Existing names
/// are matched as they are; new names are checked by [`check_name`] when they
/// are created.
fn components(path: &str) -> Result<Vec<&str>> {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    for part in &parts {
        if *part == "." || *part == ".." {
            return Err(ExFatWriteError::InvalidName {
                name: (*part).to_owned(),
                reason: NameError::Dots,
            });
        }
    }
    Ok(parts)
}

/// Runs of clusters, merged where they touch.
#[derive(Debug, Default)]
struct Runs {
    runs: Vec<(u32, u32)>,
}

impl Runs {
    fn push(&mut self, cluster: u32) {
        if let Some(last) = self.runs.last_mut()
            && last.0.checked_add(last.1) == Some(cluster)
        {
            last.1 += 1;
            return;
        }
        self.runs.push((cluster, 1));
    }

    fn clusters(&self) -> impl Iterator<Item = u32> + '_ {
        self.runs
            .iter()
            .flat_map(|&(first, count)| (0..count).map(move |index| first + index))
    }
}

/// The inactive FAT and allocation bitmap of a `TexFAT` volume.
struct Mirror {
    /// Byte offset of the inactive FAT.
    fat_start: u64,
    /// The clusters holding the inactive allocation bitmap.
    bitmap_clusters: Vec<u32>,
    /// Whether the inactive copy differed from the active one when the volume
    /// was opened (and has not been copied over yet).
    stale: bool,
}

/// A block of the FAT in memory.
struct Block {
    bytes: Vec<u8>,
    dirty: bool,
}

/// An exFAT volume open for writing. Every public operation leaves the image
/// consistent when it returns (also on errors other than I/O errors); see the
/// module documentation for the order of writes.
pub struct ExFatWriter<D> {
    device: D,
    volume: ExFatVolume,
    limits: Limits,
    upcase: Upcase,
    fat: BTreeMap<u64, Block>,
    /// The allocation bitmap (bit `n` is cluster `n + 2`) and the clusters
    /// holding it.
    bitmap: Vec<u8>,
    bitmap_clusters: Vec<u32>,
    /// Blocks of the bitmap (of [`ExFatWriter::bitmap_block`] bytes) changed
    /// in memory.
    bitmap_dirty: BTreeSet<usize>,
    free: u32,
    /// Where the free cluster search starts.
    next_free: u32,
    /// `PercentInUse` as on the volume (`None`: 0xFF, not kept).
    percent: Option<u8>,
    /// Whether the free clusters changed since `PercentInUse` was written.
    percent_dirty: bool,
    /// The inactive FAT and bitmap (`TexFAT` volumes only).
    mirror: Option<Mirror>,
}

impl<D: Read + Write + Seek> ExFatWriter<D> {
    /// Opens the exFAT volume in `region` of `device` for writing
    /// ([`ExFatVolume::open`] checks, then [`ExFatWriter::new`]).
    pub fn open(
        mut device: D,
        region: Region,
        limits: Limits,
        cancel: &CancelToken,
    ) -> Result<Self> {
        let volume = ExFatVolume::open(&mut device, region)?;
        Self::new(device, volume, limits, cancel)
    }

    /// Opens `volume` (checked by [`ExFatVolume::open`]) of `device` for
    /// writing: checks the boot regions, loads the up-case table and the
    /// allocation bitmap, reads every folder and follows every chain, and
    /// refuses unsafe volumes ([`ExFatWriteError::Unsafe`]).
    pub fn new(
        device: D,
        volume: ExFatVolume,
        limits: Limits,
        cancel: &CancelToken,
    ) -> Result<Self> {
        let geometry = volume.geometry.clone();
        if geometry.from_backup {
            return Err(unsafe_volume(UnsafeVolume::BootRegion));
        }
        if geometry.flags & FLAG_VOLUME_DIRTY != 0 {
            return Err(unsafe_volume(UnsafeVolume::Dirty));
        }
        if geometry.flags & FLAG_MEDIA_FAILURE != 0 {
            return Err(unsafe_volume(UnsafeVolume::MediaFailure));
        }
        if geometry.revision != REVISION {
            return Err(unsafe_volume(UnsafeVolume::Revision));
        }
        if u64::from(geometry.clusters).div_ceil(8) > MAX_BITMAP_BYTES {
            return Err(unsafe_volume(UnsafeVolume::TooLarge));
        }
        let mut writer = Self {
            device,
            volume,
            limits,
            upcase: Upcase::ascii(),
            fat: BTreeMap::new(),
            bitmap: Vec::new(),
            bitmap_clusters: Vec::new(),
            bitmap_dirty: BTreeSet::new(),
            free: 0,
            next_free: 2,
            percent: None,
            percent_dirty: false,
            mirror: None,
        };
        writer.compare_boot_regions()?;
        let mut boot = [0_u8; 1];
        writer.read(PERCENT_IN_USE, &mut boot)?;
        writer.percent = (boot[0] <= 100).then_some(boot[0]);
        let root = writer.read_listing(&writer.root_dir())?;
        writer.load_upcase(&root)?;
        writer.load_bitmap(&root)?;
        match writer.survey(cancel) {
            Err(ExFatWriteError::Unsafe(UnsafeVolume::BitmapMismatch))
                if writer.inactive_bitmap_matches(cancel)? =>
            {
                return Err(unsafe_volume(UnsafeVolume::StaleActiveBitmap));
            }
            result => {
                result?;
            }
        }
        writer.compare_copies(cancel)?;
        Ok(writer)
    }

    /// On a `TexFAT` volume whose active bitmap marks clusters of files as
    /// free: whether the inactive bitmap describes the files (with the active
    /// FAT). That is what a driver that keeps only the first bitmap (and
    /// writes every FAT, as the Linux driver does) leaves after changing a
    /// volume whose second copy is active: a valid volume for it, not a
    /// damaged one, but one whose active copy is stale.
    fn inactive_bitmap_matches(&mut self, cancel: &CancelToken) -> Result<bool> {
        let Some(mirror) = &self.mirror else {
            return Ok(false);
        };
        let clusters = mirror.bitmap_clusters.clone();
        let len = self.bitmap.len() as u64;
        let inactive = self.read_clusters(&clusters, len, UnsafeVolume::Bitmap)?;
        let active = std::mem::replace(&mut self.bitmap, inactive);
        let surveyed = self.survey(cancel);
        self.bitmap = active;
        match surveyed {
            Ok(_) => Ok(true),
            Err(ExFatWriteError::Unsafe(_) | ExFatWriteError::Invalid(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// The volume written to.
    pub fn volume(&self) -> &ExFatVolume {
        &self.volume
    }

    /// The device written to (everything is written back after each operation).
    pub fn get_ref(&self) -> &D {
        &self.device
    }

    /// The device written to, to sync it.
    pub fn get_mut(&mut self) -> &mut D {
        &mut self.device
    }

    /// Free clusters.
    pub fn free_clusters(&self) -> u32 {
        self.free
    }

    /// Free bytes (free clusters times the cluster size).
    pub fn free_bytes(&self) -> u64 {
        u64::from(self.free) * self.geometry().cluster_bytes
    }

    /// The device, after writing everything back.
    pub fn into_inner(mut self) -> Result<D> {
        self.commit()?;
        Ok(self.device)
    }

    /// The file or folder `path` as [`ExFatVolume::scan`] lists it (its path
    /// as stored).
    pub fn entry(&mut self, path: &str) -> Result<ExFatEntry> {
        let (folder, listing, index) = self.locate(path)?;
        let item = &listing.items[index];
        let file = self.checked_set(&item.raw)?;
        let is_dir = item.is_dir();
        Ok(ExFatEntry {
            path: if folder.path.is_empty() {
                file.name
            } else {
                format!("{}/{}", folder.path, file.name)
            },
            is_dir,
            size: if is_dir { 0 } else { file.size },
            data: if is_dir {
                super::DataRef::default()
            } else {
                file.data
            },
            attributes: file.attributes & (ATTR_CHANGEABLE | ATTR_DIRECTORY),
            modified: file.modified,
            created: file.created,
            accessed: file.accessed,
        })
    }

    /// Checks the whole volume again as [`ExFatWriter::new`] does and counts
    /// how clusters are used.
    pub fn check(&mut self, cancel: &CancelToken) -> Result<Usage> {
        self.commit()?;
        self.survey(cancel)
    }

    // ----- device access ---------------------------------------------------

    fn read(&mut self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        read_at(&mut self.device, self.volume.region, offset, buffer)?;
        Ok(())
    }

    fn write(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        let region = self.volume.region;
        let outside =
            ExFatWriteError::Invalid(crate::n_!("disk image data lies outside the image"));
        let start = offset
            .checked_add(bytes.len() as u64)
            .filter(|&end| end <= region.len)
            .and_then(|_| region.offset.checked_add(offset))
            .ok_or(outside)?;
        self.device.seek(SeekFrom::Start(start))?;
        self.device.write_all(bytes)?;
        Ok(())
    }

    fn geometry(&self) -> &Geometry {
        &self.volume.geometry
    }

    /// The main and the backup boot regions must agree (but for the volume
    /// flags and `PercentInUse`, which only the main one keeps).
    fn compare_boot_regions(&mut self) -> Result<()> {
        let sector = self.geometry().sector_bytes;
        let len = usize::try_from(sector * BOOT_REGION_SECTORS).unwrap_or(0);
        let mut main = vec![0; len];
        let mut backup = vec![0; len];
        self.read(0, &mut main)?;
        self.read(sector * BOOT_REGION_SECTORS, &mut backup)
            .map_err(|_| unsafe_volume(UnsafeVolume::BootRegion))?;
        for at in [106, 107, 112] {
            backup[at] = main[at];
        }
        if main != backup {
            return Err(unsafe_volume(UnsafeVolume::BootRegion));
        }
        Ok(())
    }

    /// Reads the clusters of an allocation of the root folder (`len` bytes
    /// along the chain from `first`).
    fn read_allocation(&mut self, first: u32, len: u64, error: UnsafeVolume) -> Result<Vec<u8>> {
        let cluster_bytes = self.geometry().cluster_bytes;
        let clusters = self
            .chain_prefix(first, len.div_ceil(cluster_bytes))
            .map_err(|_| unsafe_volume(error))?;
        self.read_clusters(&clusters, len, error)
    }

    /// Reads the first `len` bytes of `clusters` (enough clusters for `len`).
    fn read_clusters(
        &mut self,
        clusters: &[u32],
        len: u64,
        error: UnsafeVolume,
    ) -> Result<Vec<u8>> {
        let cluster_bytes = self.geometry().cluster_bytes;
        let mut bytes = vec![0; usize::try_from(len).map_err(|_| unsafe_volume(error))?];
        for (index, cluster) in clusters.iter().enumerate() {
            let start = index as u64 * cluster_bytes;
            let end = (start + cluster_bytes).min(len);
            let offset = self.geometry().cluster_offset(*cluster);
            let (from, to) = (
                usize::try_from(start).unwrap_or(0),
                usize::try_from(end).unwrap_or(0),
            );
            self.read(offset, &mut bytes[from..to])?;
        }
        Ok(bytes)
    }

    /// Loads the up-case table. A missing table, or one that fails its
    /// checksum, refuses the volume; a table that does not map every unit
    /// (lcmd's own test volumes once had one) is replaced by the
    /// standard table, as the Linux driver does ([`Upcase::of_volume`]).
    fn load_upcase(&mut self, root: &Listing) -> Result<()> {
        let Some((first, len, checksum)) = root.upcase else {
            return Err(unsafe_volume(UnsafeVolume::UpcaseTable));
        };
        if len == 0 || len > MAX_UPCASE_BYTES || len % 2 != 0 {
            return Err(unsafe_volume(UnsafeVolume::UpcaseTable));
        }
        let bytes = self.read_allocation(first, len, UnsafeVolume::UpcaseTable)?;
        if table_checksum(&bytes) != checksum {
            return Err(unsafe_volume(UnsafeVolume::UpcaseTable));
        }
        self.upcase = Upcase::of_volume(Some(&bytes), checksum).0;
        Ok(())
    }

    /// Loads the active allocation bitmap and, on a `TexFAT` volume, finds the
    /// inactive one: one bitmap per FAT, the one whose `BitmapIdentifier`
    /// (bit 0 of `BitmapFlags`) is the `ActiveFat` in use.
    fn load_bitmap(&mut self, root: &Listing) -> Result<()> {
        let geometry = self.geometry().clone();
        let needed = u64::from(geometry.clusters).div_ceil(8);
        let checked = |&(first, len, _): &(u32, u64, u8)| -> Result<u32> {
            if len < needed || len > needed + geometry.cluster_bytes {
                Err(unsafe_volume(UnsafeVolume::Bitmap))
            } else {
                Ok(first)
            }
        };
        let (active, inactive) = match root.bitmaps.as_slice() {
            [single] if geometry.fat_count == 1 => (checked(single)?, None),
            [one, two] if geometry.fat_count == 2 && (one.2 ^ two.2) & 1 == 1 => {
                let (active, inactive) = if one.2 & 1 == geometry.active_fat {
                    (one, two)
                } else {
                    (two, one)
                };
                (checked(active)?, Some(checked(inactive)?))
            }
            _ => return Err(unsafe_volume(UnsafeVolume::Bitmap)),
        };
        let count = needed.div_ceil(geometry.cluster_bytes);
        self.bitmap_clusters = self
            .chain_prefix(active, count)
            .map_err(|_| unsafe_volume(UnsafeVolume::Bitmap))?;
        let clusters = self.bitmap_clusters.clone();
        self.bitmap = self.read_clusters(&clusters, needed, UnsafeVolume::Bitmap)?;
        if let Some(inactive) = inactive {
            let bitmap_clusters = self
                .chain_prefix(inactive, count)
                .map_err(|_| unsafe_volume(UnsafeVolume::Bitmap))?;
            let other = 1 - u64::from(geometry.active_fat);
            self.mirror = Some(Mirror {
                fat_start: geometry.first_fat + other * geometry.fat_bytes,
                bitmap_clusters,
                stale: false,
            });
        }
        Ok(())
    }

    /// Bytes of the FAT that hold entries (of clusters 0 to the last one).
    fn fat_used_bytes(&self) -> u64 {
        (u64::from(self.geometry().clusters) + 2) * 4
    }

    /// On a `TexFAT` volume, compares the inactive FAT and bitmap with the
    /// active ones (as on the device) and remembers whether they differ.
    fn compare_copies(&mut self, cancel: &CancelToken) -> Result<()> {
        let Some(mirror) = &self.mirror else {
            return Ok(());
        };
        let (inactive_fat, clusters) = (mirror.fat_start, mirror.bitmap_clusters.clone());
        let len = self.bitmap.len() as u64;
        let mut stale = self.read_clusters(&clusters, len, UnsafeVolume::Bitmap)? != self.bitmap;
        let active_fat = self.geometry().fat_start();
        let used = self.fat_used_bytes();
        let mut start = 0;
        while !stale && start < used {
            if cancel.is_cancelled() {
                return Err(ExFatWriteError::Cancelled);
            }
            let (active, inactive) = self.fat_blocks(active_fat, inactive_fat, start)?;
            stale = active != inactive;
            start += FAT_BLOCK;
        }
        if let Some(mirror) = &mut self.mirror {
            mirror.stale = stale;
        }
        Ok(())
    }

    /// The FAT block at `start` of the FATs at `first` and `second`, as on the
    /// device.
    fn fat_blocks(&mut self, first: u64, second: u64, start: u64) -> Result<(Vec<u8>, Vec<u8>)> {
        let len = FAT_BLOCK.min(self.fat_used_bytes() - start);
        let mut one = vec![0; usize::try_from(len).unwrap_or(0)];
        let mut two = one.clone();
        self.read(first + start, &mut one)?;
        self.read(second + start, &mut two)?;
        Ok((one, two))
    }

    /// Copies the active FAT and bitmap (as on the device) over the inactive
    /// ones when they differed at opening. Runs before any write-back of the
    /// FAT or the bitmap, so later write-backs keep the copies equal.
    fn sync_mirror(&mut self) -> Result<()> {
        let Some(mirror) = self.mirror.as_ref().filter(|mirror| mirror.stale) else {
            return Ok(());
        };
        let (inactive_fat, inactive_bitmap) = (mirror.fat_start, mirror.bitmap_clusters.clone());
        let active_fat = self.geometry().fat_start();
        let used = self.fat_used_bytes();
        let mut start = 0;
        while start < used {
            let (active, inactive) = self.fat_blocks(active_fat, inactive_fat, start)?;
            if active != inactive {
                self.write(inactive_fat + start, &active)?;
            }
            start += FAT_BLOCK;
        }
        let clusters = self.bitmap_clusters.clone();
        let len = self.bitmap.len() as u64;
        let active = self.read_clusters(&clusters, len, UnsafeVolume::Bitmap)?;
        let cluster_bytes = usize::try_from(self.geometry().cluster_bytes).unwrap_or(0);
        for (piece, &cluster) in active.chunks(cluster_bytes).zip(&inactive_bitmap) {
            let offset = self.geometry().cluster_offset(cluster);
            self.write(offset, piece)?;
        }
        if let Some(mirror) = &mut self.mirror {
            mirror.stale = false;
        }
        Ok(())
    }

    // ----- the FAT ---------------------------------------------------------

    /// The cached block holding FAT byte `at`.
    fn fat_block(&mut self, at: u64) -> Result<&mut Block> {
        let fat_bytes = self.geometry().fat_bytes;
        if at >= fat_bytes {
            return Err(ExFatWriteError::Invalid(crate::n_!(
                "exFAT chain points outside the cluster heap"
            )));
        }
        let start = at / FAT_BLOCK * FAT_BLOCK;
        if !self.fat.contains_key(&start) {
            if self.fat.len() >= FAT_CACHE_BLOCKS {
                self.flush_fat()?;
                self.fat.clear();
            }
            let len = FAT_BLOCK.min(fat_bytes - start);
            let mut bytes = vec![0; usize::try_from(len).unwrap_or(0)];
            let fat_start = self.geometry().fat_start();
            self.read(fat_start + start, &mut bytes)?;
            self.fat.insert(
                start,
                Block {
                    bytes,
                    dirty: false,
                },
            );
        }
        self.fat
            .get_mut(&start)
            .ok_or(ExFatWriteError::Invalid(crate::n_!("exFAT FAT cache miss")))
    }

    fn fat_get(&mut self, cluster: u32) -> Result<u32> {
        let at = u64::from(cluster) * 4;
        let block = self.fat_block(at)?;
        let index = usize::try_from(at % FAT_BLOCK).unwrap_or(0);
        Ok(u32_at(&block.bytes, index))
    }

    fn fat_set(&mut self, cluster: u32, value: u32) -> Result<()> {
        let at = u64::from(cluster) * 4;
        let block = self.fat_block(at)?;
        let index = usize::try_from(at % FAT_BLOCK).unwrap_or(0);
        set_u32(&mut block.bytes, index, value);
        block.dirty = true;
        Ok(())
    }

    /// Writes changed FAT blocks back: to the active FAT, then (`TexFAT`) the
    /// same blocks to the inactive one. Blocks stay dirty until both are
    /// written.
    fn flush_fat(&mut self) -> Result<()> {
        let dirty: Vec<u64> = self
            .fat
            .iter()
            .filter(|(_, block)| block.dirty)
            .map(|(&start, _)| start)
            .collect();
        if dirty.is_empty() {
            return Ok(());
        }
        self.sync_mirror()?;
        let targets = [
            Some(self.geometry().fat_start()),
            self.mirror.as_ref().map(|mirror| mirror.fat_start),
        ];
        for fat_start in targets.into_iter().flatten() {
            for &start in &dirty {
                let Some(block) = self.fat.get(&start) else {
                    continue;
                };
                let bytes = block.bytes.clone();
                self.write(fat_start + start, &bytes)?;
            }
        }
        for start in dirty {
            if let Some(block) = self.fat.get_mut(&start) {
                block.dirty = false;
            }
        }
        Ok(())
    }

    /// The cluster after `cluster` in its chain, `None` at the end.
    fn next(&mut self, cluster: u32) -> Result<Option<u32>> {
        let value = self.fat_get(cluster)?;
        if value >= 0xFFFF_FFF8 {
            Ok(None)
        } else if self.geometry().valid_cluster(value) {
            Ok(Some(value))
        } else {
            Err(unsafe_volume(UnsafeVolume::InvalidChain))
        }
    }

    /// The first `count` clusters of the chain from `first` (fewer when it is
    /// shorter: [`UnsafeVolume::ChainTooShort`]); fails on loops and invalid
    /// links.
    fn chain_prefix(&mut self, first: u32, count: u64) -> Result<Vec<u32>> {
        let mut clusters = Vec::new();
        self.walk_chain(first, Some(count), &mut |cluster| {
            clusters.push(cluster);
            Ok(())
        })?;
        if (clusters.len() as u64) < count {
            return Err(unsafe_volume(UnsafeVolume::ChainTooShort));
        }
        Ok(clusters)
    }

    /// Follows the chain from `first` (at most `limit` clusters), calling
    /// `visit` for each cluster; fails on loops and invalid links. Returns the
    /// number of clusters.
    fn walk_chain(
        &mut self,
        first: u32,
        limit: Option<u64>,
        visit: &mut dyn FnMut(u32) -> Result<()>,
    ) -> Result<u64> {
        if !self.geometry().valid_cluster(first) {
            return Err(unsafe_volume(UnsafeVolume::InvalidChain));
        }
        let mut visited = Visited::new();
        let mut cluster = first;
        let mut count = 0;
        loop {
            if limit.is_some_and(|limit| count >= limit) {
                return Ok(count);
            }
            if !visited.insert(cluster) {
                return Err(unsafe_volume(UnsafeVolume::ChainLoop));
            }
            visit(cluster)?;
            count += 1;
            match self.next(cluster)? {
                Some(next) => cluster = next,
                None => return Ok(count),
            }
        }
    }

    /// The clusters holding `data` (its `DataLength`), checked to lie in the
    /// heap.
    fn data_clusters(&mut self, data: Data) -> Result<Runs> {
        let mut runs = Runs::default();
        if data.first == 0 {
            return Ok(runs);
        }
        let count = self.geometry().clusters_for(data.size);
        if data.contiguous {
            let count32 = u32::try_from(count)
                .ok()
                .filter(|&count| self.geometry().valid_run(data.first, u64::from(count)))
                .ok_or(unsafe_volume(UnsafeVolume::InvalidChain))?;
            runs.runs.push((data.first, count32));
        } else {
            for cluster in self.chain_prefix(data.first, count)? {
                runs.push(cluster);
            }
        }
        Ok(runs)
    }

    // ----- the allocation bitmap -------------------------------------------

    /// Bytes of the bitmap written back at a time (inside one cluster).
    fn bitmap_block(&self) -> usize {
        usize::try_from(self.geometry().cluster_bytes.min(4096)).unwrap_or(512)
    }

    fn is_free(&self, cluster: u32) -> bool {
        let bit = (cluster - 2) as usize;
        self.bitmap[bit / 8] & (1 << (bit % 8)) == 0
    }

    fn mark(&mut self, cluster: u32, used: bool) {
        let bit = (cluster - 2) as usize;
        let mask = 1 << (bit % 8);
        if used {
            self.bitmap[bit / 8] |= mask;
            self.free -= 1;
        } else {
            self.bitmap[bit / 8] &= !mask;
            self.free += 1;
        }
        let block = bit / 8 / self.bitmap_block();
        self.bitmap_dirty.insert(block);
        self.percent_dirty = true;
    }

    /// Takes the free cluster `cluster`.
    fn take(&mut self, cluster: u32) {
        self.mark(cluster, true);
        let max = self.geometry().max_cluster();
        self.next_free = if cluster >= max { 2 } else { cluster + 1 };
    }

    fn release(&mut self, cluster: u32) {
        self.mark(cluster, false);
    }

    fn release_runs(&mut self, runs: &Runs) {
        let clusters: Vec<u32> = runs.clusters().collect();
        for cluster in clusters {
            self.release(cluster);
        }
    }

    /// The first run of `count` free clusters, from the search hint on, then
    /// from the start.
    fn find_run(&self, count: u64) -> Option<u32> {
        let max = self.geometry().max_cluster();
        if count == 0 || count > u64::from(self.free) {
            return None;
        }
        let search = |from: u32, to: u32| -> Option<u32> {
            let mut start = from;
            let mut run = 0_u64;
            let mut cluster = from;
            while cluster <= to {
                let bit = (cluster - 2) as usize;
                if bit.is_multiple_of(8) && self.bitmap[bit / 8] == 0xFF {
                    run = 0;
                    cluster = cluster.saturating_add(8);
                    start = cluster;
                    continue;
                }
                if self.is_free(cluster) {
                    if run == 0 {
                        start = cluster;
                    }
                    run += 1;
                    if run == count {
                        return Some(start);
                    }
                } else {
                    run = 0;
                }
                cluster = cluster.checked_add(1)?;
            }
            None
        };
        let hint = if self.geometry().valid_cluster(self.next_free) {
            self.next_free
        } else {
            2
        };
        search(hint, max).or_else(|| search(2, max))
    }

    /// Writes changed blocks of the bitmap back: to the active bitmap, then
    /// (`TexFAT`) the same blocks to the inactive one. Blocks stay dirty until
    /// both are written.
    fn flush_bitmap(&mut self) -> Result<()> {
        if self.bitmap_dirty.is_empty() {
            return Ok(());
        }
        self.sync_mirror()?;
        let block = self.bitmap_block();
        let cluster_bytes = usize::try_from(self.geometry().cluster_bytes).unwrap_or(block);
        let copies = [
            Some(&self.bitmap_clusters),
            self.mirror.as_ref().map(|mirror| &mirror.bitmap_clusters),
        ];
        // Device offset and bitmap range of every block to write, in order.
        let mut writes = Vec::new();
        for clusters in copies.into_iter().flatten() {
            for &index in &self.bitmap_dirty {
                let start = index * block;
                let end = (start + block).min(self.bitmap.len());
                let Some(&cluster) = clusters.get(start / cluster_bytes) else {
                    return Err(ExFatWriteError::Invalid(crate::n_!(
                        "exFAT allocation bitmap cache miss"
                    )));
                };
                let offset =
                    self.geometry().cluster_offset(cluster) + (start % cluster_bytes) as u64;
                writes.push((offset, start, end));
            }
        }
        for (offset, start, end) in writes {
            let bytes = self.bitmap[start..end].to_vec();
            self.write(offset, &bytes)?;
        }
        self.bitmap_dirty.clear();
        Ok(())
    }

    fn no_space(&self) -> ExFatWriteError {
        ExFatWriteError::NoSpace {
            available: self.free_bytes(),
        }
    }

    fn check_space(&self, clusters: u64) -> Result<()> {
        if clusters > u64::from(self.free) {
            Err(self.no_space())
        } else {
            Ok(())
        }
    }

    /// Writes the bitmap and the FAT back, then `PercentInUse`.
    fn commit(&mut self) -> Result<()> {
        self.flush_bitmap()?;
        self.flush_fat()?;
        if let Some(percent) = self.percent
            && self.percent_dirty
        {
            let clusters = u64::from(self.geometry().clusters);
            let used = clusters - u64::from(self.free);
            let now = u8::try_from(used * 100 / clusters).unwrap_or(100);
            if now != percent {
                self.write(PERCENT_IN_USE, &[now])?;
                self.percent = Some(now);
            }
            self.percent_dirty = false;
        }
        self.device.flush()?;
        Ok(())
    }

    /// Commits after an operation, returning its result (its error first).
    fn finish<T>(&mut self, result: Result<T>) -> Result<T> {
        let committed = self.commit();
        let value = result?;
        committed?;
        Ok(value)
    }

    // ----- checks ----------------------------------------------------------

    /// Follows every chain reachable from the root (no loops, no cluster held
    /// twice, every cluster allocated in the bitmap, files within their chain)
    /// and counts the free clusters, the used ones and the rest as lost.
    fn survey(&mut self, cancel: &CancelToken) -> Result<Usage> {
        let geometry = self.geometry().clone();
        let max = geometry.max_cluster();
        let words = usize::try_from(max / 64 + 1).unwrap_or(0);
        let mut owned = vec![0_u64; words];
        let mut used = 0_u32;
        let mut mark = |writer: &Self, cluster: u32| -> Result<()> {
            let word = usize::try_from(cluster / 64).unwrap_or(0);
            let bit = 1_u64 << (cluster % 64);
            if owned[word] & bit != 0 {
                return Err(unsafe_volume(UnsafeVolume::CrossLinked));
            }
            if writer.is_free(cluster) {
                return Err(unsafe_volume(UnsafeVolume::BitmapMismatch));
            }
            owned[word] |= bit;
            used += 1;
            Ok(())
        };
        let root = self.read_listing(&self.root_dir())?;
        let mut allocations = vec![];
        for &(first, len, _) in &root.bitmaps {
            allocations.push((first, len));
        }
        if let Some((first, len, _)) = root.upcase {
            allocations.push((first, len));
        }
        for (first, len) in allocations {
            let count = geometry.clusters_for(len);
            for cluster in self.chain_prefix(first, count)? {
                mark(self, cluster)?;
            }
        }
        let mut records = 0_usize;
        let mut pending = VecDeque::from([(self.root_dir(), 0_usize)]);
        while let Some((dir, depth)) = pending.pop_front() {
            if cancel.is_cancelled() {
                return Err(ExFatWriteError::Cancelled);
            }
            let listing = self.read_listing(&dir)?;
            for &cluster in &listing.clusters {
                mark(self, cluster)?;
            }
            records = records.saturating_add(listing.end);
            if records > self.limits.max_records {
                return Err(ExFatWriteError::Invalid(crate::n_!(
                    "archive entry limit exceeded"
                )));
            }
            for item in &listing.items {
                if item.is_dir() {
                    if depth >= self.limits.max_depth {
                        return Err(ExFatWriteError::Invalid(crate::n_!(
                            "disk image folder nesting limit exceeded"
                        )));
                    }
                    pending.push_back((Self::child_dir(&listing, item, self), depth + 1));
                    continue;
                }
                let runs = self.data_clusters(item.data())?;
                for cluster in runs.clusters() {
                    if cluster % 65_536 == 0 && cancel.is_cancelled() {
                        return Err(ExFatWriteError::Cancelled);
                    }
                    mark(self, cluster)?;
                }
            }
        }
        let mut free = 0_u32;
        let mut first_free = None;
        for cluster in 2..=max {
            if cluster % 65_536 == 0 && cancel.is_cancelled() {
                return Err(ExFatWriteError::Cancelled);
            }
            if self.is_free(cluster) {
                free += 1;
                first_free.get_or_insert(cluster);
            }
        }
        self.free = free;
        if let Some(cluster) = first_free
            && !self.geometry().valid_cluster(self.next_free)
        {
            self.next_free = cluster;
        }
        Ok(Usage {
            free,
            used,
            lost: geometry.clusters.saturating_sub(free).saturating_sub(used),
        })
    }

    // ----- folders ---------------------------------------------------------

    fn root_dir(&self) -> Dir {
        Dir {
            data: Data {
                first: self.geometry().root_cluster,
                contiguous: false,
                size: 0,
                valid: 0,
            },
            root: true,
            entry: None,
        }
    }

    /// The folder `item` of `listing`.
    fn child_dir(listing: &Listing, item: &Item, writer: &Self) -> Dir {
        let offsets = (item.slot..=item.last_slot())
            .map(|slot| writer.slot_offset(listing, slot))
            .collect();
        Dir {
            data: item.data(),
            root: false,
            entry: Some((item.raw.clone(), offsets)),
        }
    }

    fn slots_per_cluster(&self) -> usize {
        usize::try_from(self.geometry().cluster_bytes).unwrap_or(0) / ENTRY
    }

    fn slot_offset(&self, listing: &Listing, slot: usize) -> u64 {
        let per_cluster = self.slots_per_cluster();
        let cluster = listing.clusters[slot / per_cluster];
        self.geometry().cluster_offset(cluster) + ((slot % per_cluster) * ENTRY) as u64
    }

    /// The set of `raw`, checked as the reader checks it.
    fn checked_set(&self, raw: &RawSet) -> Result<super::FileSet> {
        let mut set = EntrySet::new();
        for entry in raw {
            set.push(entry);
        }
        Ok(set.file(self.geometry())?)
    }

    fn read_listing(&mut self, dir: &Dir) -> Result<Listing> {
        let geometry = self.geometry().clone();
        let clusters = if dir.root {
            let mut clusters = Vec::new();
            let limit = MAX_DIR_BYTES / geometry.cluster_bytes;
            let count = self.walk_chain(dir.data.first, Some(limit + 1), &mut |cluster| {
                clusters.push(cluster);
                Ok(())
            })?;
            if count > limit {
                return Err(ExFatWriteError::Invalid(crate::n_!(
                    "exFAT folder is too large"
                )));
            }
            clusters
        } else {
            if dir.data.size == 0 || dir.data.first == 0 {
                return Err(ExFatWriteError::Invalid(crate::n_!(
                    "exFAT folder without clusters"
                )));
            }
            if dir.data.size > MAX_DIR_BYTES {
                return Err(ExFatWriteError::Invalid(crate::n_!(
                    "exFAT folder is too large"
                )));
            }
            self.data_clusters(dir.data)?.clusters().collect()
        };
        let per_cluster = self.slots_per_cluster();
        let slots = if dir.root {
            clusters.len() * per_cluster
        } else {
            usize::try_from(dir.data.size).unwrap_or(0) / ENTRY
        };
        let mut listing = Listing {
            dir: dir.clone(),
            clusters,
            slots,
            used: Vec::new(),
            end: slots,
            items: Vec::new(),
            bitmaps: Vec::new(),
            upcase: None,
        };
        let mut buffer = vec![0; usize::try_from(geometry.cluster_bytes).unwrap_or(0)];
        // The set being collected: its first slot, its entries, how many.
        let mut pending: Option<(usize, RawSet, usize)> = None;
        'clusters: for index in 0..listing.clusters.len() {
            let offset = geometry.cluster_offset(listing.clusters[index]);
            self.read(offset, &mut buffer)?;
            for (at, entry) in buffer.as_chunks::<ENTRY>().0.iter().enumerate() {
                let slot = index * per_cluster + at;
                if slot >= slots {
                    break 'clusters;
                }
                let kind = entry[0];
                if kind == 0 {
                    listing.end = slot;
                    break 'clusters;
                }
                let in_use = kind & IN_USE != 0;
                listing.used.push(in_use);
                if let Some((first, mut raw, expected)) = pending.take() {
                    if kind != TYPE_STREAM && kind != TYPE_NAME {
                        return Err(if in_use && kind & SECONDARY != 0 {
                            unsafe_volume(UnsafeVolume::UnknownEntries)
                        } else {
                            ExFatWriteError::Invalid(crate::n_!(
                                "incomplete exFAT directory entry set"
                            ))
                        });
                    }
                    raw.push(*entry);
                    if raw.len() < expected {
                        pending = Some((first, raw, expected));
                    } else {
                        let item = self.item(raw, first)?;
                        listing.items.push(item);
                    }
                    continue;
                }
                if !in_use {
                    continue;
                }
                match kind {
                    TYPE_FILE => {
                        let secondary = usize::from(entry[1]);
                        if !(2..=18).contains(&secondary) {
                            return Err(ExFatWriteError::Invalid(crate::n_!(
                                "bad exFAT secondary entry count"
                            )));
                        }
                        pending = Some((slot, vec![*entry], secondary + 1));
                    }
                    TYPE_BITMAP if dir.root => {
                        listing
                            .bitmaps
                            .push((u32_at(entry, 20), u64_at(entry, 24), entry[1]));
                    }
                    TYPE_UPCASE if dir.root => {
                        listing.upcase =
                            Some((u32_at(entry, 20), u64_at(entry, 24), u32_at(entry, 4)));
                    }
                    TYPE_LABEL | TYPE_GUID if dir.root => {}
                    TYPE_PADDING => {}
                    // Left in use by an interrupted deletion (the File entry
                    // goes first): skipped as the reader skips them, and
                    // their slots are free.
                    TYPE_STREAM | TYPE_NAME => {
                        if let Some(used) = listing.used.last_mut() {
                            *used = false;
                        }
                    }
                    _ => return Err(unsafe_volume(UnsafeVolume::UnknownEntries)),
                }
            }
        }
        if pending.is_some() {
            return Err(ExFatWriteError::Invalid(crate::n_!(
                "incomplete exFAT directory entry set"
            )));
        }
        Ok(listing)
    }

    /// The item of a complete entry set whose File entry is at `slot`.
    fn item(&self, raw: RawSet, slot: usize) -> Result<Item> {
        let file = self.checked_set(&raw)?;
        let units: Vec<u16> = file.name.encode_utf16().collect();
        // Exactly the name entries the name needs (no vendor entries).
        if raw.len() != 2 + usize::from(raw[1][3]).div_ceil(NAME_UNITS_PER_ENTRY) {
            return Err(unsafe_volume(UnsafeVolume::UnknownEntries));
        }
        if file.size > 0 && Data::of(&raw[1]).first == 0 {
            return Err(ExFatWriteError::Invalid(crate::n_!(
                "exFAT file without clusters"
            )));
        }
        Ok(Item {
            upper: self.upcase.upper_all(&units),
            name: file.name,
            raw,
            slot,
        })
    }

    /// Resolves the folder at `parts`.
    fn folder(&mut self, parts: &[&str]) -> Result<Folder> {
        let root = self.root_dir();
        let mut folder = Folder {
            chain_of_folders: vec![root.data.first],
            dir: root,
            path: String::new(),
            depth: 0,
        };
        for part in parts {
            let listing = self.read_listing(&folder.dir)?;
            let shown = |folder: &Folder| {
                if folder.path.is_empty() {
                    (*part).to_owned()
                } else {
                    format!("{}/{part}", folder.path)
                }
            };
            let upper = self.upper(part);
            let index = listing
                .find(&upper)
                .ok_or_else(|| ExFatWriteError::NotFound(shown(&folder)))?;
            let item = &listing.items[index];
            if !item.is_dir() {
                return Err(ExFatWriteError::NotADirectory(shown(&folder)));
            }
            folder.path = if folder.path.is_empty() {
                item.name.clone()
            } else {
                format!("{}/{}", folder.path, item.name)
            };
            folder.dir = Self::child_dir(&listing, item, self);
            folder.depth += 1;
            folder.chain_of_folders.push(item.data().first);
        }
        Ok(folder)
    }

    fn upper(&self, name: &str) -> Vec<u16> {
        let units: Vec<u16> = name.encode_utf16().collect();
        self.upcase.upper_all(&units)
    }

    /// The parent folder of `path`, its listing and the last component.
    fn parent<'p>(&mut self, path: &'p str) -> Result<(Folder, Listing, &'p str)> {
        let parts = components(path)?;
        let Some((name, parents)) = parts.split_last() else {
            return Err(ExFatWriteError::Root);
        };
        let folder = self.folder(parents)?;
        let listing = self.read_listing(&folder.dir)?;
        Ok((folder, listing, name))
    }

    /// The existing entry at `path`.
    fn locate(&mut self, path: &str) -> Result<(Folder, Listing, usize)> {
        let (folder, listing, name) = self.parent(path)?;
        let index = listing
            .find(&self.upper(name))
            .ok_or_else(|| ExFatWriteError::NotFound(path.to_owned()))?;
        Ok((folder, listing, index))
    }

    /// Checks the path limits for `name` in `folder` (`is_dir`: a folder).
    fn check_limits(
        &self,
        folder: &Folder,
        name: &str,
        is_dir: bool,
        below: (usize, usize),
    ) -> Result<String> {
        let path = if folder.path.is_empty() {
            name.to_owned()
        } else {
            format!("{}/{name}", folder.path)
        };
        let (extra_depth, extra_bytes) = below;
        if path.len() + extra_bytes > MAX_PATH_BYTES {
            return Err(ExFatWriteError::PathTooLong(path));
        }
        let depth = folder.depth + 1 + extra_depth;
        let allowed = if is_dir {
            self.limits.max_depth
        } else {
            self.limits.max_depth + 1
        };
        if depth > allowed {
            return Err(ExFatWriteError::PathTooDeep(path));
        }
        Ok(path)
    }

    /// Checks that `name` is free in `listing` (but for the item `except`);
    /// returns its UTF-16 units.
    fn new_name(
        &self,
        listing: &Listing,
        name: &str,
        path: &str,
        except: Option<usize>,
    ) -> Result<Vec<u16>> {
        check_name(name).map_err(|reason| ExFatWriteError::InvalidName {
            name: name.to_owned(),
            reason,
        })?;
        if let Some(index) = listing.find(&self.upper(name))
            && Some(index) != except
        {
            return Err(ExFatWriteError::AlreadyExists(path.to_owned()));
        }
        Ok(name.encode_utf16().collect())
    }

    fn set_slots(units: &[u16]) -> usize {
        2 + units.len().div_ceil(NAME_UNITS_PER_ENTRY)
    }

    /// Clusters a folder needs to grow by to hold a run of `count` slots.
    fn growth(
        &self,
        listing: &Listing,
        count: usize,
        also_free: Option<(usize, usize)>,
    ) -> Result<u64> {
        if listing.free_run(count, also_free).is_some() {
            return Ok(0);
        }
        let per_cluster = self.slots_per_cluster();
        let missing = count.saturating_sub(listing.trailing_free(also_free));
        let clusters = missing.div_ceil(per_cluster);
        let bytes = ((listing.slots + clusters * per_cluster) * ENTRY) as u64;
        if bytes > MAX_DIR_BYTES {
            return Err(ExFatWriteError::DirectoryFull);
        }
        Ok(clusters as u64)
    }

    /// Adds `count` zeroed clusters to the folder of `listing`: after its last
    /// cluster when that one is followed by free clusters (a `NoFatChain`
    /// folder stays one), else as a FAT chain. Then writes the folder's new
    /// size into its entry set.
    fn grow(&mut self, listing: &mut Listing, count: u64) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        self.check_space(count)?;
        let cluster_bytes = self.geometry().cluster_bytes;
        let zero = vec![0; usize::try_from(cluster_bytes).unwrap_or(0)];
        let max = self.geometry().max_cluster();
        let mut contiguous = listing.dir.data.contiguous && !listing.dir.root;
        for _ in 0..count {
            let last = *listing
                .clusters
                .last()
                .ok_or(ExFatWriteError::Invalid(crate::n_!(
                    "exFAT folder without clusters"
                )))?;
            let follows = last < max && self.is_free(last + 1);
            let cluster = if contiguous && follows {
                last + 1
            } else {
                self.find_run(1).ok_or_else(|| self.no_space())?
            };
            // Zeroed and allocated before it is linked.
            let offset = self.geometry().cluster_offset(cluster);
            self.write(offset, &zero)?;
            self.take(cluster);
            self.flush_bitmap()?;
            if !(contiguous && cluster == last + 1) {
                if contiguous {
                    self.chain_run(&listing.clusters)?;
                    contiguous = false;
                }
                // The new end first, then the link to it.
                self.fat_set(cluster, END_OF_CHAIN)?;
                self.flush_fat()?;
                self.fat_set(last, cluster)?;
                self.flush_fat()?;
            }
            listing.clusters.push(cluster);
            listing.slots += self.slots_per_cluster();
        }
        listing.dir.data.contiguous = contiguous;
        if let Some((mut raw, offsets)) = listing.dir.entry.take() {
            let size = listing.clusters.len() as u64 * cluster_bytes;
            let data = Data {
                size,
                valid: size,
                contiguous,
                ..listing.dir.data
            };
            data.store(&mut raw[1]);
            seal(&mut raw);
            self.rewrite_set(&offsets, &raw)?;
            listing.dir.data = data;
            listing.dir.entry = Some((raw, offsets));
        }
        Ok(())
    }

    /// Writes the FAT entries of the consecutive clusters `clusters` (a
    /// `NoFatChain` file or folder becoming a chain), the last one ending the
    /// chain.
    fn chain_run(&mut self, clusters: &[u32]) -> Result<()> {
        for pair in clusters.windows(2) {
            self.fat_set(pair[0], pair[1])?;
        }
        if let Some(&last) = clusters.last() {
            self.fat_set(last, END_OF_CHAIN)?;
        }
        Ok(())
    }

    /// Writes the entries `raw` at `offsets` (one write per run of adjacent
    /// entries).
    fn rewrite_set(&mut self, offsets: &[u64], raw: &RawSet) -> Result<()> {
        let mut index = 0;
        while index < raw.len() {
            let mut end = index + 1;
            while end < raw.len() && offsets[end] == offsets[end - 1] + ENTRY as u64 {
                end += 1;
            }
            let bytes: Vec<u8> = raw[index..end].iter().flatten().copied().collect();
            self.write(offsets[index], &bytes)?;
            index = end;
        }
        Ok(())
    }

    /// Writes the new entry set `raw` into the first free run of `listing`
    /// (growing the folder beforehand is the caller's job): its secondary
    /// entries first, the File entry last.
    fn write_set(
        &mut self,
        listing: &Listing,
        raw: &RawSet,
        also_free: Option<(usize, usize)>,
    ) -> Result<()> {
        let count = raw.len();
        let start = listing
            .free_run(count, also_free)
            .ok_or(ExFatWriteError::DirectoryFull)?;
        let end = start + count;
        // A run past the end marker moves it behind the run first.
        if end > listing.end && end < listing.slots {
            let offset = self.slot_offset(listing, end);
            self.write(offset, &[0; ENTRY])?;
        }
        let offsets: Vec<u64> = (start..end)
            .map(|slot| self.slot_offset(listing, slot))
            .collect();
        let secondary: RawSet = raw[1..].to_vec();
        self.rewrite_set(&offsets[1..], &secondary)?;
        self.write(offsets[0], &raw[0])
    }

    /// Clears the in-use bits of the entry set of `item`: the File entry first.
    fn delete_set(&mut self, listing: &Listing, item: &Item) -> Result<()> {
        for (index, entry) in item.raw.iter().enumerate() {
            let offset = self.slot_offset(listing, item.slot + index);
            self.write(offset, &[entry[0] & !IN_USE])?;
        }
        Ok(())
    }

    fn rewrite_item(&mut self, listing: &Listing, item: &Item, raw: &RawSet) -> Result<()> {
        let offsets: Vec<u64> = (item.slot..=item.last_slot())
            .map(|slot| self.slot_offset(listing, slot))
            .collect();
        self.rewrite_set(&offsets, raw)
    }

    // ----- operations ------------------------------------------------------

    /// Creates the folder `path` (its parent must exist), with `now` as its
    /// times: one zeroed cluster, `NoFatChain`.
    pub fn create_dir(&mut self, path: &str, now: SystemTime) -> Result<()> {
        let result = self.create_dir_inner(path, now);
        self.finish(result)
    }

    fn create_dir_inner(&mut self, path: &str, now: SystemTime) -> Result<()> {
        let (folder, mut listing, name) = self.parent(path)?;
        let full = self.check_limits(&folder, name, true, (0, 0))?;
        let units = self.new_name(&listing, name, &full, None)?;
        let growth = self.growth(&listing, Self::set_slots(&units), None)?;
        self.check_space(1 + growth)?;
        self.grow(&mut listing, growth)?;
        let cluster = self.find_run(1).ok_or_else(|| self.no_space())?;
        let cluster_bytes = self.geometry().cluster_bytes;
        let zero = vec![0; usize::try_from(cluster_bytes).unwrap_or(0)];
        let offset = self.geometry().cluster_offset(cluster);
        self.write(offset, &zero)?;
        self.take(cluster);
        self.flush_bitmap()?;
        let mut file = [0_u8; ENTRY];
        set_u16(&mut file, 4, ATTR_DIRECTORY);
        set_created(&mut file, now);
        set_modified(&mut file, now);
        set_accessed(&mut file, now);
        let data = Data {
            first: cluster,
            contiguous: true,
            size: cluster_bytes,
            valid: cluster_bytes,
        };
        let raw = build_set(&self.upcase, &units, file, data);
        if let Err(error) = self.write_set(&listing, &raw, None) {
            self.release(cluster);
            return Err(error);
        }
        Ok(())
    }

    /// Writes the file `path` (its parent must exist) with the data `data`
    /// yields, and returns its size. `size`, when known, is checked against the
    /// free space before anything is written and used to find a free run for
    /// the whole file (the data may still turn out shorter or longer). The data
    /// goes to newly allocated clusters; on errors (also of `data`) and
    /// cancellation they are freed again and the volume is as before.
    /// Overwriting replaces the file's data, size and modification time and
    /// sets its archive bit; the old clusters are freed after the entry set
    /// points at the new ones, so the volume needs room for both.
    pub fn write_file(
        &mut self,
        path: &str,
        data: &mut dyn Read,
        size: Option<u64>,
        options: FileOptions,
        cancel: &CancelToken,
    ) -> Result<u64> {
        let result = self.write_file_inner(path, data, size, options, cancel);
        self.finish(result)
    }

    fn write_file_inner(
        &mut self,
        path: &str,
        data: &mut dyn Read,
        size: Option<u64>,
        options: FileOptions,
        cancel: &CancelToken,
    ) -> Result<u64> {
        let (folder, mut listing, name) = self.parent(path)?;
        let needed = size.map_or(0, |size| self.geometry().clusters_for(size));
        let modified = options.modified.unwrap_or(options.now);
        if let Some(index) = listing.find(&self.upper(name)) {
            let item = listing.items[index].clone();
            if item.is_dir() {
                return Err(ExFatWriteError::IsADirectory(path.to_owned()));
            }
            if !options.overwrite {
                return Err(ExFatWriteError::AlreadyExists(path.to_owned()));
            }
            self.check_space(needed)?;
            let old = self.data_clusters(item.data())?;
            let (new, runs) = self.write_data(data, size, cancel)?;
            let mut raw = item.raw.clone();
            new.store(&mut raw[1]);
            let attributes = u16_at(&raw[0], 4) | ATTR_ARCHIVE;
            set_u16(&mut raw[0], 4, attributes);
            set_modified(&mut raw[0], modified);
            set_accessed(&mut raw[0], options.now);
            seal(&mut raw);
            if let Err(error) = self.rewrite_item(&listing, &item, &raw) {
                self.release_runs(&runs);
                return Err(error);
            }
            self.release_runs(&old);
            return Ok(new.size);
        }
        let full = self.check_limits(&folder, name, false, (0, 0))?;
        let units = self.new_name(&listing, name, &full, None)?;
        let growth = self.growth(&listing, Self::set_slots(&units), None)?;
        self.check_space(needed + growth)?;
        self.grow(&mut listing, growth)?;
        let (new, runs) = self.write_data(data, size, cancel)?;
        let mut file = [0_u8; ENTRY];
        set_u16(&mut file, 4, ATTR_ARCHIVE);
        set_created(&mut file, options.now);
        set_modified(&mut file, modified);
        set_accessed(&mut file, options.now);
        let raw = build_set(&self.upcase, &units, file, new);
        if let Err(error) = self.write_set(&listing, &raw, None) {
            self.release_runs(&runs);
            return Err(error);
        }
        Ok(new.size)
    }

    /// Streams `data` into new clusters (`size`, when known, picks a free run
    /// for all of it), then writes the bitmap and the FAT back; returns where
    /// the data lies and its clusters. Frees the clusters on errors.
    fn write_data(
        &mut self,
        data: &mut dyn Read,
        size: Option<u64>,
        cancel: &CancelToken,
    ) -> Result<(Data, Runs)> {
        let mut runs = Runs::default();
        let mut stored = Data {
            contiguous: true,
            ..Data::default()
        };
        let result = (|| {
            let cluster_bytes = self.geometry().cluster_bytes;
            let max = self.geometry().max_cluster();
            let planned = size.map_or(1, |size| self.geometry().clusters_for(size).max(1));
            let mut buffer = vec![0; usize::try_from(cluster_bytes).unwrap_or(0)];
            let mut last = 0_u32;
            let mut count = 0_u64;
            loop {
                if cancel.is_cancelled() {
                    return Err(ExFatWriteError::Cancelled);
                }
                let filled = fill(data, &mut buffer).map_err(ExFatWriteError::Source)?;
                if filled == 0 {
                    break;
                }
                stored.size += filled as u64;
                buffer[filled..].fill(0);
                let cluster = if count == 0 {
                    self.find_run(planned)
                        .or_else(|| self.find_run(1))
                        .ok_or_else(|| self.no_space())?
                } else if stored.contiguous && last < max && self.is_free(last + 1) {
                    last + 1
                } else {
                    let left = planned.saturating_sub(count).max(1);
                    let next = self
                        .find_run(left)
                        .or_else(|| self.find_run(1))
                        .ok_or_else(|| self.no_space())?;
                    if stored.contiguous {
                        let clusters: Vec<u32> = runs.clusters().collect();
                        self.chain_run(&clusters)?;
                        stored.contiguous = false;
                    }
                    self.fat_set(last, next)?;
                    next
                };
                self.take(cluster);
                runs.push(cluster);
                if !stored.contiguous {
                    self.fat_set(cluster, END_OF_CHAIN)?;
                }
                if count == 0 {
                    stored.first = cluster;
                }
                let offset = self.geometry().cluster_offset(cluster);
                self.write(offset, &buffer)?;
                last = cluster;
                count += 1;
                if filled < buffer.len() {
                    break;
                }
            }
            self.flush_bitmap()?;
            self.flush_fat()
        })();
        match result {
            Ok(()) => {
                stored.valid = stored.size;
                if stored.first == 0 {
                    stored = Data::default();
                }
                Ok((stored, runs))
            }
            Err(error) => {
                self.release_runs(&runs);
                Err(error)
            }
        }
    }

    /// Deletes the file `path`: its entry set, then its clusters. Folders are
    /// [`ExFatWriteError::IsADirectory`]; the read-only attribute is not
    /// checked (that is the caller's policy).
    pub fn remove_file(&mut self, path: &str) -> Result<()> {
        let result = self.remove_inner(path, false);
        self.finish(result)
    }

    /// Deletes the empty folder `path`. Deleting a tree is the caller's job:
    /// delete its contents first.
    pub fn remove_dir(&mut self, path: &str) -> Result<()> {
        let result = self.remove_inner(path, true);
        self.finish(result)
    }

    fn remove_inner(&mut self, path: &str, dir: bool) -> Result<()> {
        let (_, listing, index) = self.locate(path)?;
        let item = listing.items[index].clone();
        let is_dir = item.is_dir();
        if is_dir && !dir {
            return Err(ExFatWriteError::IsADirectory(path.to_owned()));
        }
        if !is_dir && dir {
            return Err(ExFatWriteError::NotADirectory(path.to_owned()));
        }
        if is_dir {
            let contents = self.read_listing(&Self::child_dir(&listing, &item, self))?;
            if !contents.items.is_empty() {
                return Err(ExFatWriteError::DirectoryNotEmpty(path.to_owned()));
            }
        }
        // Checked before the entry set goes.
        let runs = self.data_clusters(item.data())?;
        self.delete_set(&listing, &item)?;
        self.release_runs(&runs);
        Ok(())
    }

    /// Renames or moves the file or folder `from` to `to` (whose parent must
    /// exist) inside the volume, keeping its data, times and attributes. An
    /// existing `to` is [`ExFatWriteError::AlreadyExists`] (unless it is `from`
    /// itself, as when only the case changes); a folder cannot move into
    /// itself.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let result = self.rename_inner(from, to);
        self.finish(result)
    }

    fn rename_inner(&mut self, from: &str, to: &str) -> Result<()> {
        let (source_folder, source_listing, index) = self.locate(from)?;
        let item = source_listing.items[index].clone();
        let (target_folder, mut target_listing, name) = self.parent(to)?;
        let is_dir = item.is_dir();
        let first = item.data().first;
        let same_folder = source_folder.dir.data.first == target_folder.dir.data.first;
        if is_dir && target_folder.chain_of_folders.contains(&first) {
            return Err(ExFatWriteError::MoveIntoItself);
        }
        if same_folder && item.name == name {
            return Ok(());
        }
        let below = if is_dir {
            self.subtree_extent(Self::child_dir(&source_listing, &item, self))?
        } else {
            (0, 0)
        };
        let full = self.check_limits(&target_folder, name, is_dir, below)?;
        let except = same_folder.then_some(index);
        let units = self.new_name(&target_listing, name, &full, except)?;
        let also_free = same_folder.then_some((item.slot, item.last_slot()));
        let growth = self.growth(&target_listing, Self::set_slots(&units), also_free)?;
        self.check_space(growth)?;
        self.grow(&mut target_listing, growth)?;
        let raw = build_set(&self.upcase, &units, item.raw[0], item.data());
        let source_listing = if same_folder {
            &target_listing
        } else {
            &source_listing
        };
        self.delete_set(source_listing, &item)?;
        self.write_set(&target_listing, &raw, also_free)
    }

    /// The deepest folder nesting below the folder `dir` and the longest
    /// relative path (in bytes, with the leading `/`) of anything inside it.
    fn subtree_extent(&mut self, dir: Dir) -> Result<(usize, usize)> {
        let mut pending = VecDeque::from([(dir, 0_usize, 0_usize)]);
        let mut visited = Visited::new();
        let (mut depth, mut bytes) = (0, 0);
        let mut records = 0_usize;
        while let Some((dir, dir_depth, dir_bytes)) = pending.pop_front() {
            if !visited.insert(dir.data.first) {
                return Err(unsafe_volume(UnsafeVolume::CrossLinked));
            }
            let listing = self.read_listing(&dir)?;
            records = records.saturating_add(listing.end);
            if records > self.limits.max_records {
                return Err(ExFatWriteError::Invalid(crate::n_!(
                    "archive entry limit exceeded"
                )));
            }
            for item in &listing.items {
                let item_bytes = dir_bytes + 1 + item.name.len();
                bytes = bytes.max(item_bytes);
                if item.is_dir() {
                    depth = depth.max(dir_depth + 1);
                    if depth > self.limits.max_depth {
                        return Err(ExFatWriteError::Invalid(crate::n_!(
                            "disk image folder nesting limit exceeded"
                        )));
                    }
                    pending.push_back((
                        Self::child_dir(&listing, item, self),
                        dir_depth + 1,
                        item_bytes,
                    ));
                }
            }
        }
        Ok((depth, bytes))
    }

    /// Sets the given times of the file or folder `path`.
    pub fn set_times(&mut self, path: &str, times: EntryTimes) -> Result<()> {
        let result = self.update_entry(path, &mut |file| {
            if let Some(time) = times.modified {
                set_modified(file, time);
            }
            if let Some(time) = times.created {
                set_created(file, time);
            }
            if let Some(time) = times.accessed {
                set_accessed(file, time);
            }
        });
        self.finish(result)
    }

    /// Sets the read-only, hidden, system and archive bits of `path` to those in
    /// `attributes` ([`ATTR_CHANGEABLE`]; other bits are ignored).
    pub fn set_attributes(&mut self, path: &str, attributes: u16) -> Result<()> {
        let result = self.update_entry(path, &mut |file| {
            let old = u16_at(file, 4);
            set_u16(
                file,
                4,
                (old & !ATTR_CHANGEABLE) | (attributes & ATTR_CHANGEABLE),
            );
        });
        self.finish(result)
    }

    fn update_entry(&mut self, path: &str, change: &mut dyn FnMut(&mut [u8; ENTRY])) -> Result<()> {
        let (_, listing, index) = self.locate(path)?;
        let item = &listing.items[index];
        let mut raw = item.raw.clone();
        change(&mut raw[0]);
        seal(&mut raw);
        self.rewrite_item(&listing, item, &raw)
    }
}

/// Reads into `buffer` until it is full or `data` ends; returns the bytes read.
fn fill(data: &mut dyn Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match data.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

#[cfg(test)]
#[path = "write_tests.rs"]
mod tests;
