//! A writer for FAT12, FAT16 and FAT32 volumes in a [`Region`] of any
//! `Read + Write + Seek` (a floppy image file, a partition of a disk image).
//!
//! [`FatWriter::open`] checks the volume as the reader does and then refuses
//! volumes that are unsafe to change ([`UnsafeVolume`]): FAT copies that differ,
//! the "not cleanly unmounted" or "disk error" flags (FAT\[1\] and the boot
//! sector), and cluster chains that loop, are cross-linked (two chains, or two
//! entries, share a cluster), hold a free, bad or out-of-range cluster or are
//! shorter than their file. To find those it reads the whole FAT and every
//! folder once, bounded by [`Limits`] and stoppable with a [`CancelToken`].
//!
//! Operations work on `/`-separated paths inside the volume, matched without
//! regard to case against long and short names: [`FatWriter::create_dir`],
//! [`FatWriter::write_file`] (new or overwritten, streamed from a `Read`),
//! [`FatWriter::remove_file`], [`FatWriter::remove_dir`] (empty folders only:
//! deleting a tree is the caller's job, children first), [`FatWriter::rename`]
//! (also moves within the volume), [`FatWriter::set_times`] and
//! [`FatWriter::set_attributes`]. Each operation either completes or fails with
//! a typed [`FatWriteError`]; checks that can fail (names, collisions, space,
//! depth) run before anything is written.
//!
//! # Crash safety
//!
//! Writes reach the device in an order that leaves at worst lost clusters
//! (allocated but unreferenced, which `fsck.fat` reclaims), never a directory
//! entry pointing at unwritten or free clusters:
//!
//! 1. file data and new folder clusters (zeroed, with `.` and `..`) are written
//!    first;
//! 2. then the FAT chain, in every FAT copy (the FAT is cached in blocks and
//!    written back before any directory entry that refers to it; a cluster that
//!    extends a folder is zeroed before it is linked);
//! 3. then the directory entry (long-name slots first, the short entry last; a
//!    moved end-of-folder marker is written before the entries that pass it);
//! 4. deleting writes the directory entry first (the short entry, then its
//!    long-name slots) and frees the chain afterwards; overwriting a file writes
//!    the new data to new clusters, points the entry at them, and only then
//!    frees the old chain (so it needs room for both); renaming and moving
//!    delete the old entry before writing the new one (an interruption loses
//!    the entry's clusters rather than cross-linking two entries), then fix
//!    `..` of a moved folder.
//!
//! FAT32's `FSInfo` sector (when valid) gets the exact free cluster count and the
//! next-free hint at the end of every operation; the free count itself is
//! counted from the FAT when opening. The "dirty" flags are only checked, never
//! set. The order is the order of writes to the device: durability across power
//! loss needs the caller to sync the underlying file.
//!
//! # Names
//!
//! Names are checked ([`NameError`]): no control characters or
//! `" * / : < > ? \ |`, not ending with a space or dot, not a DOS device name,
//! at most 255 UTF-16 units. A name that is a valid 8.3 name when upper-cased,
//! with base and extension each in one case, is stored as a short entry only
//! (lower-case parts with the Windows NT case flags). Any other name gets VFAT
//! long-name slots and a short alias made the Windows (and FAT specification)
//! way: upper-cased, characters that code page 437 lacks or that 8.3 names
//! forbid replaced by `_`, spaces and all but the last period removed, base cut
//! to 8 and extension to 3 characters, and a numeric tail `~1` … `~999999`
//! (cutting the base to make room) unless the result is an unchanged, unused
//! 8.3 name. (Windows NT switches to hashed aliases after `~4`; numeric tails
//! as in Windows 95 and Linux are kept here.) Collisions are checked without
//! regard to case against the long and the short names of the folder.
//!
//! # Times
//!
//! FAT stores local wall clock times, as other FAT writers (Windows, Linux,
//! mtools) do; the conversion uses the local UTC offset the application
//! installs (`set_local_utc_offset`; UTC without one, as in tests). Every time
//! comes from a parameter, never the clock, so results are deterministic.
//! Modification times are truncated to two seconds; creation times keep
//! hundredths; access times are dates.
use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::time::SystemTime;

use crate::time::dos_local_fields;
use crate::vfs::CancelToken;

use super::{
    ATTR_ARCHIVE, ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_LONG_NAME, ATTR_READ_ONLY, ATTR_SYSTEM,
    ATTR_VOLUME, CP437_HIGH, DELETED, ENTRY, FatEntry, FatError, FatType, FatVolume, Geometry,
    LFN_UNITS, Limits, LongName, MAX_LFN_UNITS, MAX_PATH_BYTES, Region, Visited, is_safe_name,
    read_at, short_checksum, short_name, u16_at, u32_at,
};

/// The attribute bits [`FatWriter::set_attributes`] changes.
pub const ATTR_CHANGEABLE: u8 = ATTR_READ_ONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_ARCHIVE;
/// The largest file FAT can hold (its size field has 32 bits).
pub const MAX_FILE_SIZE: u64 = u32::MAX as u64;
/// A folder holds at most this many 32-byte slots (2 MiB), as the specification
/// says.
pub const MAX_DIR_SLOTS: usize = 65_536;
/// Blocks of the FAT kept in memory (of [`FAT_BLOCK`] bytes) before they are
/// written back and dropped.
const FAT_CACHE_BLOCKS: usize = 256;
const FAT_BLOCK: u64 = 4096;
/// FAT bytes compared at a time while checking the copies.
const COMPARE_CHUNK: u64 = 64 * 1024;
const DOT: &[u8; 11] = b".          ";
const DOT_DOT: &[u8; 11] = b"..         ";
/// Characters besides A–Z and 0–9 that 8.3 names may hold.
const SHORT_SPECIAL: &str = "!#$%&'()-@^_`{}~";
const FSINFO_LEAD: u32 = 0x4161_5252;
const FSINFO_STRUCT: u32 = 0x6141_7272;
const FSINFO_TRAIL: u32 = 0xAA55_0000;
/// DOS device names (with or without an extension) that no file may take.
const RESERVED_NAMES: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];

/// Why a volume is not safe to write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UnsafeVolume {
    #[error("{}", crate::i18n::gettext("the FAT copies differ"))]
    FatCopiesDiffer,
    #[error("{}", crate::i18n::gettext("the volume was not cleanly unmounted"))]
    Dirty,
    #[error("{}", crate::i18n::gettext("the volume has recorded disk errors"))]
    DiskErrors,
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
    #[error("FAT names cannot contain {0:?}")]
    Character(char),
    #[error(
        "{}",
        crate::i18n::gettext("FAT names cannot end with a space or a dot")
    )]
    TrailingSpaceOrDot,
    #[error("{}", crate::i18n::gettext("the name is reserved for a device"))]
    Reserved,
}

/// Why writing to a FAT volume failed.
#[derive(Debug, thiserror::Error)]
pub enum FatWriteError {
    /// Reading or writing the image failed.
    #[error("{0}")]
    Io(#[from] io::Error),
    /// Reading the data to store failed (the `Read` given to
    /// [`FatWriter::write_file`]).
    #[error("{0}")]
    Source(io::Error),
    /// The volume is malformed or exceeds a limit; the text says how.
    #[error("{}", crate::i18n::gettext(.0))]
    Invalid(&'static str),
    #[error("the FAT volume cannot be written safely: {0}")]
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
    /// The fixed root folder of a FAT12/16 volume has no free slots left.
    #[error("{}", crate::i18n::gettext("the root folder is full"))]
    RootDirectoryFull,
    /// A folder would exceed [`MAX_DIR_SLOTS`] slots (or every short name tail
    /// is taken).
    #[error("{}", crate::i18n::gettext("the folder is full"))]
    DirectoryFull,
    #[error("not enough free space on the FAT volume ({available} bytes free)")]
    NoSpace { available: u64 },
    #[error(
        "{}",
        crate::i18n::gettext("files on FAT volumes are smaller than 4 GiB")
    )]
    FileTooLarge,
    #[error("{}", crate::i18n::gettext("a folder cannot be moved into itself"))]
    MoveIntoItself,
    #[error("{}", crate::i18n::gettext("disk image writing cancelled"))]
    Cancelled,
}

impl From<FatError> for FatWriteError {
    fn from(error: FatError) -> Self {
        match error {
            FatError::Io(error) => Self::Io(error),
            FatError::Invalid(reason) => Self::Invalid(reason),
            FatError::Cancelled => Self::Cancelled,
        }
    }
}

type Result<T, E = FatWriteError> = std::result::Result<T, E>;

/// How clusters are used, as [`FatWriter::check`] counted them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    pub free: u32,
    /// In the chain of a file or folder reachable from the root.
    pub used: u32,
    /// Marked bad.
    pub bad: u32,
    /// Allocated but in no reachable chain.
    pub lost: u32,
}

/// Options of [`FatWriter::write_file`].
#[derive(Clone, Copy, Debug)]
pub struct FileOptions {
    /// The creation and access time of a new file, and its modification time
    /// unless `modified` is given.
    pub now: SystemTime,
    pub modified: Option<SystemTime>,
    /// Replace an existing file (never a folder); otherwise an existing name is
    /// [`FatWriteError::AlreadyExists`].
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

/// Times [`FatWriter::set_times`] sets; `None` keeps a time.
#[derive(Clone, Copy, Debug, Default)]
pub struct EntryTimes {
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    /// Stored as a date.
    pub accessed: Option<SystemTime>,
}

/// Where a folder's slots are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirRef {
    /// The fixed root folder of FAT12/16.
    Fixed,
    /// A cluster chain from this cluster (the FAT32 root, every subfolder).
    Chain(u32),
}

/// A file or folder entry of a listing.
#[derive(Clone, Debug)]
struct Item {
    /// The long name when it is valid and safe, else the 8.3 name.
    name: String,
    /// The 8.3 name without the case flags (for matching).
    short: String,
    raw: [u8; ENTRY],
    /// The first long-name slot, or `slot` without one.
    first_slot: usize,
    /// The short entry.
    slot: usize,
}

/// The slots of one folder.
struct Listing {
    dir: DirRef,
    /// The chain of a [`DirRef::Chain`] folder.
    clusters: Vec<u32>,
    /// Slots in all.
    slots: usize,
    /// Whether each slot before `end` is in use.
    used: Vec<bool>,
    /// The end marker (a slot starting with 0), or `slots`.
    end: usize,
    items: Vec<Item>,
}

impl Listing {
    fn is_free(&self, slot: usize, also_free: Option<(usize, usize)>) -> bool {
        slot >= self.end
            || !self.used[slot]
            || also_free.is_some_and(|(start, end)| (start..=end).contains(&slot))
    }

    /// The first run of `count` free slots.
    fn free_run(&self, count: usize, also_free: Option<(usize, usize)>) -> Option<usize> {
        let limit = self.slots.min(MAX_DIR_SLOTS);
        let mut run = 0;
        for slot in 0..limit {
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
        let limit = self.slots.min(MAX_DIR_SLOTS);
        (0..limit)
            .rev()
            .take_while(|&slot| self.is_free(slot, also_free))
            .count()
    }

    /// The item named `name` (long or short name, without regard to case:
    /// [`super::same_name`]).
    fn find(&self, name: &str) -> Option<usize> {
        self.items.iter().position(|item| {
            super::same_name(&item.name, name) || super::same_name(&item.short, name)
        })
    }
}

/// A resolved folder.
struct Folder {
    dir: DirRef,
    /// Its path as stored (names as listed), `""` for the root.
    path: String,
    /// Path components.
    depth: usize,
    /// The first clusters of the folders from the root down to this one.
    chain_of_folders: Vec<u32>,
}

/// What a new name is stored as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredName {
    /// The 8.3 name, space padded (first byte 0x05 for 0xE5).
    pub short: [u8; 11],
    /// The Windows NT lower-case flags (0x08 base, 0x10 extension).
    pub case_flags: u8,
    /// Whether long-name slots are written.
    pub long: bool,
}

/// Checks `name` as a FAT long name.
pub fn check_name(name: &str) -> Result<(), NameError> {
    if name.is_empty() {
        return Err(NameError::Empty);
    }
    if name == "." || name == ".." {
        return Err(NameError::Dots);
    }
    if name.encode_utf16().count() > MAX_LFN_UNITS {
        return Err(NameError::TooLong);
    }
    if let Some(c) = name
        .chars()
        .find(|&c| c.is_control() || "\"*/:<>?\\|".contains(c))
    {
        return Err(NameError::Character(c));
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return Err(NameError::TrailingSpaceOrDot);
    }
    let base = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end()
        .to_ascii_uppercase();
    let device = RESERVED_NAMES.contains(&base.as_str())
        || ((base.starts_with("COM") || base.starts_with("LPT"))
            && base.len() == 4
            && matches!(base.as_bytes()[3], b'1'..=b'9'));
    if device {
        return Err(NameError::Reserved);
    }
    Ok(())
}

/// The code page 437 byte of an upper-case character allowed in 8.3 names.
fn oem_byte(c: char) -> Option<u8> {
    if c.is_ascii_uppercase() || c.is_ascii_digit() || SHORT_SPECIAL.contains(c) {
        return u8::try_from(c).ok();
    }
    if c.is_ascii() {
        return None;
    }
    let position = CP437_HIGH.chars().position(|high| high == c)?;
    // 0xFF is a no-break space: not a name character.
    u8::try_from(0x80 + position)
        .ok()
        .filter(|&byte| byte != 0xFF)
}

/// The 8.3 byte of a long-name character: upper-cased, `None` when it has none.
fn short_char(c: char) -> Option<u8> {
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(single), None) => oem_byte(single),
        _ => oem_byte(c),
    }
}

/// How `name` (checked by [`check_name`]) is stored; `taken` says whether an 8.3
/// name is in use in the folder. `None` when every numeric tail is taken.
pub fn stored_name(name: &str, taken: &dyn Fn(&[u8; 11]) -> bool) -> Option<StoredName> {
    if let Some(plain) = plain_short(name) {
        let single_case = |part: &str| {
            !(part.chars().any(|c| c.is_ascii_lowercase())
                && part.chars().any(|c| c.is_ascii_uppercase()))
        };
        let (base, extension) = name.split_once('.').unwrap_or((name, ""));
        if single_case(base) && single_case(extension) {
            let mut flags = 0;
            if base.chars().any(|c| c.is_ascii_lowercase()) {
                flags |= 0x08;
            }
            if extension.chars().any(|c| c.is_ascii_lowercase()) {
                flags |= 0x10;
            }
            return Some(StoredName {
                short: plain,
                case_flags: flags,
                long: false,
            });
        }
        if !taken(&plain) {
            return Some(StoredName {
                short: plain,
                case_flags: 0,
                long: true,
            });
        }
    }
    // The basis name: spaces and leading periods dropped; the base is what comes
    // before the last period (other periods dropped), the extension what follows.
    let compact: String = name.chars().filter(|&c| c != ' ').collect();
    let compact = compact.trim_start_matches('.');
    let (base, extension) = compact.rsplit_once('.').unwrap_or((compact, ""));
    let convert = |part: &str, max: usize| -> Vec<u8> {
        part.chars()
            .filter(|&c| c != '.')
            .map(|c| short_char(c).unwrap_or(b'_'))
            .take(max)
            .collect()
    };
    let mut base = convert(base, 8);
    if base.is_empty() {
        base.push(b'_');
    }
    let extension = convert(extension, 3);
    for number in 1..=999_999_u32 {
        let tail = format!("~{number}");
        let keep = base.len().min(8 - tail.len());
        let mut short = [b' '; 11];
        short[..keep].copy_from_slice(&base[..keep]);
        short[keep..keep + tail.len()].copy_from_slice(tail.as_bytes());
        short[8..8 + extension.len()].copy_from_slice(&extension);
        if short[0] == DELETED {
            short[0] = 0x05;
        }
        if !taken(&short) {
            return Some(StoredName {
                short,
                case_flags: 0,
                long: true,
            });
        }
    }
    None
}

/// The 8.3 name of `name` when it is one (in either case): ASCII 8.3 characters,
/// a base of 1 to 8 and an extension of up to 3 characters.
fn plain_short(name: &str) -> Option<[u8; 11]> {
    let (base, extension) = match name.split_once('.') {
        Some((base, extension)) if !extension.is_empty() && !extension.contains('.') => {
            (base, extension)
        }
        Some(_) => return None,
        None => (name, ""),
    };
    if base.is_empty() || base.len() > 8 || extension.len() > 3 {
        return None;
    }
    let mut short = [b' '; 11];
    for (part, at) in [(base, 0), (extension, 8)] {
        for (index, c) in part.chars().enumerate() {
            let upper = c.to_ascii_uppercase();
            if !upper.is_ascii() {
                return None;
            }
            short[at + index] = oem_byte(upper)?;
        }
    }
    Some(short)
}

/// Long-name slots for `name` in the order they are written (last part first).
fn long_slots(name: &str, checksum: u8) -> Vec<[u8; ENTRY]> {
    let mut units: Vec<u16> = name.encode_utf16().collect();
    let count = units.len().div_ceil(13);
    if !units.len().is_multiple_of(13) {
        units.push(0);
    }
    units.resize(count * 13, 0xFFFF);
    (1..=count)
        .rev()
        .map(|sequence| {
            let mut slot = [0_u8; ENTRY];
            // At most 20 slots: the sequence fits.
            slot[0] =
                u8::try_from(sequence).unwrap_or(0) | if sequence == count { 0x40 } else { 0 };
            slot[11] = ATTR_LONG_NAME;
            slot[13] = checksum;
            for (index, &at) in LFN_UNITS.iter().enumerate() {
                let unit = units[(sequence - 1) * 13 + index];
                slot[at..at + 2].copy_from_slice(&unit.to_le_bytes());
            }
            slot
        })
        .collect()
}

/// Splits a path into components (`""` and `/` are the root). Existing names are
/// matched as they are; new names are checked by [`check_name`] when they are
/// created.
fn components(path: &str) -> Result<Vec<&str>> {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    for part in &parts {
        if *part == "." || *part == ".." {
            return Err(FatWriteError::InvalidName {
                name: (*part).to_owned(),
                reason: NameError::Dots,
            });
        }
    }
    Ok(parts)
}

fn set_u16(entry: &mut [u8], at: usize, value: u16) {
    entry[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn set_u32(entry: &mut [u8], at: usize, value: u32) {
    entry[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn set_modified(entry: &mut [u8], time: SystemTime) {
    let (date, time, _) = dos_local_fields(time);
    set_u16(entry, 22, time);
    set_u16(entry, 24, date);
}

fn set_created(entry: &mut [u8], time: SystemTime) {
    let (date, time, hundredths) = dos_local_fields(time);
    entry[13] = hundredths;
    set_u16(entry, 14, time);
    set_u16(entry, 16, date);
}

fn set_accessed(entry: &mut [u8], time: SystemTime) {
    set_u16(entry, 18, dos_local_fields(time).0);
}

/// A block of the FAT in memory.
struct Block {
    bytes: Vec<u8>,
    dirty: bool,
}

/// A FAT volume open for writing. Every public operation leaves the image
/// consistent when it returns (also on errors other than I/O errors); see the
/// module documentation for the order of writes.
pub struct FatWriter<D> {
    device: D,
    volume: FatVolume,
    limits: Limits,
    /// Byte offsets of the FAT copies to write (the active one first).
    copies: Vec<u64>,
    fat: std::collections::BTreeMap<u64, Block>,
    free: u32,
    /// Where the free cluster search starts.
    next_free: u32,
    /// Byte offset of a valid FAT32 `FSInfo` sector.
    fsinfo: Option<u64>,
    fsinfo_dirty: bool,
}

impl<D: Read + Write + Seek> FatWriter<D> {
    /// Opens the FAT volume in `region` of `device` for writing ([`FatVolume::open`]
    /// checks, then [`FatWriter::new`]).
    pub fn open(
        mut device: D,
        region: Region,
        floppy_name: bool,
        limits: Limits,
        cancel: &CancelToken,
    ) -> Result<Self> {
        let volume = FatVolume::open(&mut device, region, floppy_name)?;
        Self::new(device, volume, limits, cancel)
    }

    /// Opens `volume` (checked by [`FatVolume::open`]) of `device` for writing:
    /// reads the whole FAT and every folder and refuses unsafe volumes
    /// ([`FatWriteError::Unsafe`]).
    pub fn new(device: D, volume: FatVolume, limits: Limits, cancel: &CancelToken) -> Result<Self> {
        let geometry = &volume.geometry;
        let first_fat = geometry
            .root_start
            .checked_sub(u64::from(geometry.fat_count) * geometry.fat_bytes)
            .ok_or(FatWriteError::Invalid(crate::n_!(
                "FAT lies outside the volume"
            )))?;
        let mut writer = Self {
            device,
            copies: Vec::new(),
            limits,
            fat: std::collections::BTreeMap::new(),
            free: 0,
            next_free: 2,
            fsinfo: None,
            fsinfo_dirty: false,
            volume,
        };
        let geometry = writer.volume.geometry.clone();
        let mut mirrored = true;
        if geometry.has_bpb {
            let mut boot = [0; 512];
            writer.read(0, &mut boot)?;
            let (extended, flags_at) = if geometry.fat_type == FatType::Fat32 {
                (0x40, 0x41)
            } else {
                (0x24, 0x25)
            };
            if matches!(boot[extended + 2], 0x28 | 0x29) && boot[flags_at] & 0x01 != 0 {
                return Err(FatWriteError::Unsafe(UnsafeVolume::Dirty));
            }
            if geometry.fat_type == FatType::Fat32 {
                mirrored = u16_at(&boot, 40) & 0x80 == 0;
                writer.fsinfo = writer.valid_fsinfo(u16_at(&boot, 48), first_fat)?;
            }
        }
        let active = geometry.fat_start;
        writer.copies.push(active);
        if mirrored {
            for index in 0..u64::from(geometry.fat_count) {
                let copy = first_fat + index * geometry.fat_bytes;
                if copy != active {
                    writer.copies.push(copy);
                }
            }
        }
        writer.check_flags()?;
        writer.compare_copies(cancel)?;
        writer.survey(cancel)?;
        if let Some(at) = writer.fsinfo {
            let mut hint = [0; 4];
            writer.read(at + 492, &mut hint)?;
            let hint = u32::from_le_bytes(hint);
            if geometry.valid_cluster(hint) {
                writer.next_free = hint;
            }
        }
        Ok(writer)
    }

    /// The volume written to.
    pub fn volume(&self) -> &FatVolume {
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

    /// The file or folder `path` as [`FatVolume::scan`] lists it: its path as
    /// stored (with the names as listed), size, first cluster, attributes and
    /// modification time.
    pub fn entry(&mut self, path: &str) -> Result<FatEntry> {
        let (folder, listing, index) = self.locate(path)?;
        let item = &listing.items[index];
        let raw = &item.raw;
        let attributes = raw[11];
        let high = if self.geometry().fat_type == FatType::Fat32 {
            u32::from(u16_at(raw, 20)) << 16
        } else {
            0
        };
        let is_dir = attributes & ATTR_DIRECTORY != 0;
        let (created, accessed) = super::entry_times(raw);
        Ok(FatEntry {
            path: if folder.path.is_empty() {
                item.name.clone()
            } else {
                format!("{}/{}", folder.path, item.name)
            },
            is_dir,
            size: if is_dir {
                0
            } else {
                u64::from(u32_at(raw, 28))
            },
            first_cluster: high | u32::from(u16_at(raw, 26)),
            attributes,
            modified: crate::time::dos_local_time(u16_at(raw, 24), u16_at(raw, 22)),
            created,
            accessed,
        })
    }

    /// Free clusters.
    pub fn free_clusters(&self) -> u32 {
        self.free
    }

    /// Free bytes (free clusters times the cluster size).
    pub fn free_bytes(&self) -> u64 {
        u64::from(self.free) * self.volume.geometry.cluster_bytes
    }

    /// The device, after writing everything back.
    pub fn into_inner(mut self) -> Result<D> {
        self.commit()?;
        Ok(self.device)
    }

    /// Checks the whole volume again as [`FatWriter::new`] does and counts how
    /// clusters are used.
    pub fn check(&mut self, cancel: &CancelToken) -> Result<Usage> {
        self.commit()?;
        self.check_flags()?;
        self.compare_copies(cancel)?;
        self.survey(cancel)
    }

    // ----- device access ---------------------------------------------------

    fn read(&mut self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        read_at(&mut self.device, self.volume.region, offset, buffer)?;
        Ok(())
    }

    fn write(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        let region = self.volume.region;
        let outside = FatWriteError::Invalid(crate::n_!("disk image data lies outside the image"));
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

    fn valid_fsinfo(&mut self, sector: u16, first_fat: u64) -> Result<Option<u64>> {
        let bytes = u64::from(self.geometry().bytes_per_sector);
        let at = u64::from(sector) * bytes;
        if sector == 0 || sector == 0xFFFF || at + 512 > first_fat {
            return Ok(None);
        }
        let mut info = [0; 512];
        self.read(at, &mut info)?;
        let valid = u32_at(&info, 0) == FSINFO_LEAD
            && u32_at(&info, 484) == FSINFO_STRUCT
            && u32_at(&info, 508) == FSINFO_TRAIL;
        Ok(valid.then_some(at))
    }

    // ----- the FAT ---------------------------------------------------------

    fn fat_bytes(&mut self, offset: u64, out: &mut [u8]) -> Result<()> {
        for (index, byte) in out.iter_mut().enumerate() {
            let at = offset + index as u64;
            let block = self.fat_block(at)?;
            // `fat_block` loaded the block holding `at`.
            *byte = block.bytes[usize::try_from(at % FAT_BLOCK).unwrap_or(0)];
        }
        Ok(())
    }

    fn set_fat_bytes(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        for (index, &byte) in bytes.iter().enumerate() {
            let at = offset + index as u64;
            let block = self.fat_block(at)?;
            block.bytes[usize::try_from(at % FAT_BLOCK).unwrap_or(0)] = byte;
            block.dirty = true;
        }
        self.fsinfo_dirty = true;
        Ok(())
    }

    /// The cached block holding FAT byte `at`.
    fn fat_block(&mut self, at: u64) -> Result<&mut Block> {
        let fat_bytes = self.geometry().fat_bytes;
        if at >= fat_bytes {
            return Err(FatWriteError::Invalid(crate::n_!(
                "FAT chain points outside the data area"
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
            let fat_start = self.geometry().fat_start;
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
            .ok_or(FatWriteError::Invalid(crate::n_!("FAT cache miss")))
    }

    /// Writes changed FAT blocks to every copy.
    fn flush_fat(&mut self) -> Result<()> {
        let dirty: Vec<u64> = self
            .fat
            .iter()
            .filter(|(_, block)| block.dirty)
            .map(|(&start, _)| start)
            .collect();
        for start in dirty {
            let Some(block) = self.fat.get_mut(&start) else {
                continue;
            };
            let bytes = std::mem::take(&mut block.bytes);
            let mut written = Ok(());
            for index in 0..self.copies.len() {
                let copy = self.copies[index];
                written = self.write(copy + start, &bytes);
                if written.is_err() {
                    break;
                }
            }
            // The block keeps its bytes (and stays dirty) when a write failed.
            if let Some(block) = self.fat.get_mut(&start) {
                block.bytes = bytes;
                block.dirty = written.is_err();
            }
            written?;
        }
        Ok(())
    }

    /// The FAT value of `cluster` (any cluster number up to the highest).
    fn fat_get(&mut self, cluster: u32) -> Result<u32> {
        let index = u64::from(cluster);
        Ok(match self.geometry().fat_type {
            FatType::Fat12 => {
                let mut raw = [0; 2];
                self.fat_bytes(index + index / 2, &mut raw)?;
                let raw = u32::from(u16::from_le_bytes(raw));
                if cluster % 2 == 1 {
                    raw >> 4
                } else {
                    raw & 0xFFF
                }
            }
            FatType::Fat16 => {
                let mut raw = [0; 2];
                self.fat_bytes(index * 2, &mut raw)?;
                u32::from(u16::from_le_bytes(raw))
            }
            FatType::Fat32 => {
                let mut raw = [0; 4];
                self.fat_bytes(index * 4, &mut raw)?;
                u32::from_le_bytes(raw) & 0x0FFF_FFFF
            }
        })
    }

    fn fat_set(&mut self, cluster: u32, value: u32) -> Result<()> {
        let index = u64::from(cluster);
        match self.geometry().fat_type {
            FatType::Fat12 => {
                let at = index + index / 2;
                let mut raw = [0; 2];
                self.fat_bytes(at, &mut raw)?;
                let old = u16::from_le_bytes(raw);
                let value = u16::try_from(value & 0xFFF).unwrap_or(0);
                let new = if cluster % 2 == 1 {
                    (old & 0x000F) | (value << 4)
                } else {
                    (old & 0xF000) | value
                };
                self.set_fat_bytes(at, &new.to_le_bytes())
            }
            FatType::Fat16 => {
                let value = u16::try_from(value & 0xFFFF).unwrap_or(0);
                self.set_fat_bytes(index * 2, &value.to_le_bytes())
            }
            FatType::Fat32 => {
                let mut raw = [0; 4];
                self.fat_bytes(index * 4, &mut raw)?;
                // The top four bits are reserved and kept.
                let new = (u32::from_le_bytes(raw) & 0xF000_0000) | (value & 0x0FFF_FFFF);
                self.set_fat_bytes(index * 4, &new.to_le_bytes())
            }
        }
    }

    fn end_of_chain(&self) -> u32 {
        match self.geometry().fat_type {
            FatType::Fat12 => 0xFFF,
            FatType::Fat16 => 0xFFFF,
            FatType::Fat32 => 0x0FFF_FFFF,
        }
    }

    /// The cluster after `cluster` in its chain, `None` at the end.
    fn next(&mut self, cluster: u32) -> Result<Option<u32>> {
        let value = self.fat_get(cluster)?;
        let fat_type = self.geometry().fat_type;
        if value >= fat_type.end_of_chain() {
            Ok(None)
        } else if value == fat_type.bad() || !self.geometry().valid_cluster(value) {
            Err(FatWriteError::Unsafe(UnsafeVolume::InvalidChain))
        } else {
            Ok(Some(value))
        }
    }

    /// Follows the chain from `first`, calling `visit` for each cluster; fails on
    /// loops and invalid links. Returns the number of clusters.
    fn walk_chain(&mut self, first: u32, visit: &mut dyn FnMut(u32) -> Result<()>) -> Result<u64> {
        if !self.geometry().valid_cluster(first) {
            return Err(FatWriteError::Unsafe(UnsafeVolume::InvalidChain));
        }
        let mut visited = Visited::new();
        let mut cluster = first;
        let mut count = 0;
        loop {
            if !visited.insert(cluster) {
                return Err(FatWriteError::Unsafe(UnsafeVolume::ChainLoop));
            }
            visit(cluster)?;
            count += 1;
            match self.next(cluster)? {
                Some(next) => cluster = next,
                None => return Ok(count),
            }
        }
    }

    fn chain(&mut self, first: u32) -> Result<Vec<u32>> {
        let mut clusters = Vec::new();
        self.walk_chain(first, &mut |cluster| {
            clusters.push(cluster);
            Ok(())
        })?;
        Ok(clusters)
    }

    /// Frees the chain from `first` (checked first, so that a broken chain is
    /// left alone).
    fn free_chain(&mut self, first: u32) -> Result<()> {
        let clusters = self.chain(first)?;
        for cluster in clusters {
            self.fat_set(cluster, 0)?;
            self.free += 1;
        }
        Ok(())
    }

    fn no_space(&self) -> FatWriteError {
        FatWriteError::NoSpace {
            available: self.free_bytes(),
        }
    }

    /// Takes a free cluster (marked as the end of a chain).
    fn allocate(&mut self) -> Result<u32> {
        if self.free == 0 {
            return Err(self.no_space());
        }
        let max = self.geometry().max_cluster();
        let start = if self.geometry().valid_cluster(self.next_free) {
            self.next_free
        } else {
            2
        };
        let mut cluster = start;
        loop {
            if self.fat_get(cluster)? == 0 {
                let end = self.end_of_chain();
                self.fat_set(cluster, end)?;
                self.free -= 1;
                self.next_free = if cluster == max { 2 } else { cluster + 1 };
                return Ok(cluster);
            }
            cluster = if cluster == max { 2 } else { cluster + 1 };
            if cluster == start {
                self.free = 0;
                return Err(self.no_space());
            }
        }
    }

    fn check_space(&self, clusters: u64) -> Result<()> {
        if clusters > u64::from(self.free) {
            Err(self.no_space())
        } else {
            Ok(())
        }
    }

    /// Writes the FAT back, then the `FSInfo` sector.
    fn commit(&mut self) -> Result<()> {
        self.flush_fat()?;
        if self.fsinfo_dirty {
            if let Some(at) = self.fsinfo {
                let mut values = [0; 8];
                values[..4].copy_from_slice(&self.free.to_le_bytes());
                values[4..].copy_from_slice(&self.next_free.to_le_bytes());
                self.write(at + 488, &values)?;
            }
            self.fsinfo_dirty = false;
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

    fn check_flags(&mut self) -> Result<()> {
        let flags = self.fat_get(1)?;
        let (clean, no_errors) = match self.geometry().fat_type {
            FatType::Fat12 => return Ok(()),
            FatType::Fat16 => (0x8000, 0x4000),
            FatType::Fat32 => (0x0800_0000, 0x0400_0000),
        };
        if flags & clean == 0 {
            return Err(FatWriteError::Unsafe(UnsafeVolume::Dirty));
        }
        if flags & no_errors == 0 {
            return Err(FatWriteError::Unsafe(UnsafeVolume::DiskErrors));
        }
        Ok(())
    }

    fn compare_copies(&mut self, cancel: &CancelToken) -> Result<()> {
        let fat_bytes = self.geometry().fat_bytes;
        let mut active = Vec::new();
        let mut other = Vec::new();
        let mut at = 0;
        while at < fat_bytes && self.copies.len() > 1 {
            if cancel.is_cancelled() {
                return Err(FatWriteError::Cancelled);
            }
            let len = usize::try_from(COMPARE_CHUNK.min(fat_bytes - at)).unwrap_or(0);
            active.resize(len, 0);
            other.resize(len, 0);
            self.read(self.copies[0] + at, &mut active)?;
            for index in 1..self.copies.len() {
                self.read(self.copies[index] + at, &mut other)?;
                if active != other {
                    return Err(FatWriteError::Unsafe(UnsafeVolume::FatCopiesDiffer));
                }
            }
            at += len as u64;
        }
        Ok(())
    }

    /// Counts free and bad clusters, checks every chain reachable from the root
    /// (no loops, no cluster in two chains, files within their chain) and
    /// counts the rest as lost. Sets the free count.
    fn survey(&mut self, cancel: &CancelToken) -> Result<Usage> {
        let geometry = self.geometry().clone();
        let max = geometry.max_cluster();
        let mut free = 0;
        let mut bad = 0;
        let mut next_free = None;
        for cluster in 2..=max {
            if cluster % 65_536 == 0 && cancel.is_cancelled() {
                return Err(FatWriteError::Cancelled);
            }
            let value = self.fat_get(cluster)?;
            if value == 0 {
                free += 1;
                next_free.get_or_insert(cluster);
            } else if value == geometry.fat_type.bad() {
                bad += 1;
            } else if value < geometry.fat_type.end_of_chain() && !geometry.valid_cluster(value) {
                return Err(FatWriteError::Unsafe(UnsafeVolume::InvalidChain));
            }
        }
        self.free = free;
        if let Some(cluster) = next_free {
            self.next_free = cluster;
        }
        let words = usize::try_from(max / 64 + 1).unwrap_or(0);
        let mut owned = vec![0_u64; words];
        let mut used = 0_u32;
        let mut records = 0_usize;
        let mut mark = |cluster: u32| -> Result<()> {
            let word = usize::try_from(cluster / 64).unwrap_or(0);
            let bit = 1_u64 << (cluster % 64);
            if owned[word] & bit != 0 {
                return Err(FatWriteError::Unsafe(UnsafeVolume::CrossLinked));
            }
            owned[word] |= bit;
            used += 1;
            Ok(())
        };
        let root = self.root();
        let mut pending = VecDeque::from([(root, 0_usize)]);
        while let Some((dir, depth)) = pending.pop_front() {
            if cancel.is_cancelled() {
                return Err(FatWriteError::Cancelled);
            }
            if let DirRef::Chain(first) = dir {
                self.walk_chain(first, &mut mark)?;
            }
            let listing = self.read_listing(dir)?;
            records = records.saturating_add(listing.end);
            if records > self.limits.max_records {
                return Err(FatWriteError::Invalid(crate::n_!(
                    "archive entry limit exceeded"
                )));
            }
            for item in &listing.items {
                let cluster = self.entry_cluster(&item.raw);
                if item.raw[11] & ATTR_DIRECTORY != 0 {
                    if depth >= self.limits.max_depth {
                        return Err(FatWriteError::Invalid(crate::n_!(
                            "disk image folder nesting limit exceeded"
                        )));
                    }
                    if !geometry.valid_cluster(cluster) {
                        return Err(FatWriteError::Unsafe(UnsafeVolume::InvalidChain));
                    }
                    pending.push_back((DirRef::Chain(cluster), depth + 1));
                    continue;
                }
                let size = u64::from(u32_at(&item.raw, 28));
                if size == 0 && !geometry.valid_cluster(cluster) {
                    // An empty file; a stray cluster number is ignored (and
                    // cleared when the entry is rewritten).
                    continue;
                }
                let count = self.walk_chain(cluster, &mut mark)?;
                if count.saturating_mul(geometry.cluster_bytes) < size {
                    return Err(FatWriteError::Unsafe(UnsafeVolume::ChainTooShort));
                }
            }
        }
        Ok(Usage {
            free,
            used,
            bad,
            lost: (max - 1)
                .saturating_sub(free)
                .saturating_sub(bad)
                .saturating_sub(used),
        })
    }

    // ----- folders ---------------------------------------------------------

    fn root(&self) -> DirRef {
        if self.geometry().fat_type == FatType::Fat32 {
            DirRef::Chain(self.geometry().root_cluster)
        } else {
            DirRef::Fixed
        }
    }

    /// The first cluster of a short entry.
    fn entry_cluster(&self, raw: &[u8]) -> u32 {
        let high = if self.geometry().fat_type == FatType::Fat32 {
            u32::from(u16_at(raw, 20)) << 16
        } else {
            0
        };
        high | u32::from(u16_at(raw, 26))
    }

    fn set_entry_cluster(&self, raw: &mut [u8], cluster: u32) {
        let high = if self.geometry().fat_type == FatType::Fat32 {
            cluster >> 16
        } else {
            0
        };
        set_u16(raw, 20, u16::try_from(high).unwrap_or(0));
        set_u16(raw, 26, u16::try_from(cluster & 0xFFFF).unwrap_or(0));
    }

    /// The cluster number `..` holds for a folder in `dir` (0 for the root).
    fn parent_value(&self, dir: DirRef) -> u32 {
        match dir {
            DirRef::Chain(first) if dir != self.root() => first,
            _ => 0,
        }
    }

    fn slots_per_cluster(&self) -> usize {
        usize::try_from(self.geometry().cluster_bytes).unwrap_or(0) / ENTRY
    }

    fn read_listing(&mut self, dir: DirRef) -> Result<Listing> {
        let geometry = self.geometry().clone();
        let mut listing = Listing {
            dir,
            clusters: Vec::new(),
            slots: 0,
            used: Vec::new(),
            end: 0,
            items: Vec::new(),
        };
        let mut long = LongName::new();
        let mut run_start = 0;
        let mut buffer = Vec::new();
        let mut ended = false;
        match dir {
            DirRef::Fixed => {
                listing.slots = usize::try_from(geometry.root_bytes).unwrap_or(0) / ENTRY;
                let sector = u64::from(geometry.bytes_per_sector);
                let mut at = 0;
                while at < geometry.root_bytes && !ended {
                    let len = sector.min(geometry.root_bytes - at);
                    buffer.resize(usize::try_from(len).unwrap_or(0), 0);
                    self.read(geometry.root_start + at, &mut buffer)?;
                    let first = usize::try_from(at).unwrap_or(0) / ENTRY;
                    ended = parse(&mut listing, &buffer, first, &mut long, &mut run_start);
                    at += len;
                }
            }
            DirRef::Chain(first) => {
                listing.clusters = self.chain(first)?;
                let per_cluster = self.slots_per_cluster();
                listing.slots = listing.clusters.len() * per_cluster;
                buffer.resize(usize::try_from(geometry.cluster_bytes).unwrap_or(0), 0);
                for index in 0..listing.clusters.len() {
                    if ended {
                        break;
                    }
                    let cluster = listing.clusters[index];
                    self.read(geometry.cluster_offset(cluster), &mut buffer)?;
                    ended = parse(
                        &mut listing,
                        &buffer,
                        index * per_cluster,
                        &mut long,
                        &mut run_start,
                    );
                }
            }
        }
        if !ended {
            listing.end = listing.slots;
        }
        Ok(listing)
    }

    fn slot_offset(&self, listing: &Listing, slot: usize) -> u64 {
        match listing.dir {
            DirRef::Fixed => self.geometry().root_start + (slot * ENTRY) as u64,
            DirRef::Chain(_) => {
                let per_cluster = self.slots_per_cluster();
                let cluster = listing.clusters[slot / per_cluster];
                self.geometry().cluster_offset(cluster) + ((slot % per_cluster) * ENTRY) as u64
            }
        }
    }

    /// Resolves the folder at `parts`.
    fn folder(&mut self, parts: &[&str]) -> Result<Folder> {
        let root = self.root();
        let mut folder = Folder {
            dir: root,
            path: String::new(),
            depth: 0,
            chain_of_folders: Vec::new(),
        };
        if let DirRef::Chain(first) = root {
            folder.chain_of_folders.push(first);
        }
        for part in parts {
            let listing = self.read_listing(folder.dir)?;
            let shown = |folder: &Folder| {
                if folder.path.is_empty() {
                    (*part).to_owned()
                } else {
                    format!("{}/{part}", folder.path)
                }
            };
            let index = listing
                .find(part)
                .ok_or_else(|| FatWriteError::NotFound(shown(&folder)))?;
            let item = &listing.items[index];
            if item.raw[11] & ATTR_DIRECTORY == 0 {
                return Err(FatWriteError::NotADirectory(shown(&folder)));
            }
            let cluster = self.entry_cluster(&item.raw);
            if !self.geometry().valid_cluster(cluster) {
                return Err(FatWriteError::Invalid(crate::n_!(
                    "FAT folder lies outside the data area"
                )));
            }
            folder.path = if folder.path.is_empty() {
                item.name.clone()
            } else {
                format!("{}/{}", folder.path, item.name)
            };
            folder.dir = DirRef::Chain(cluster);
            folder.depth += 1;
            folder.chain_of_folders.push(cluster);
        }
        Ok(folder)
    }

    /// The parent folder of `path`, its listing and the last component.
    fn parent<'p>(&mut self, path: &'p str) -> Result<(Folder, Listing, &'p str)> {
        let parts = components(path)?;
        let Some((name, parents)) = parts.split_last() else {
            return Err(FatWriteError::Root);
        };
        let folder = self.folder(parents)?;
        let listing = self.read_listing(folder.dir)?;
        Ok((folder, listing, name))
    }

    /// The existing entry at `path`.
    fn locate(&mut self, path: &str) -> Result<(Folder, Listing, usize)> {
        let (folder, listing, name) = self.parent(path)?;
        let index = listing
            .find(name)
            .ok_or_else(|| FatWriteError::NotFound(path.to_owned()))?;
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
            return Err(FatWriteError::PathTooLong(path));
        }
        let depth = folder.depth + 1 + extra_depth;
        let allowed = if is_dir {
            self.limits.max_depth
        } else {
            self.limits.max_depth + 1
        };
        if depth > allowed {
            return Err(FatWriteError::PathTooDeep(path));
        }
        Ok(path)
    }

    /// Checks that `name` is free in `listing` (but for the item `except`) and
    /// works out how it is stored.
    fn new_name(
        listing: &Listing,
        name: &str,
        path: &str,
        except: Option<usize>,
    ) -> Result<StoredName> {
        check_name(name).map_err(|reason| FatWriteError::InvalidName {
            name: name.to_owned(),
            reason,
        })?;
        if let Some(index) = listing.find(name)
            && Some(index) != except
        {
            return Err(FatWriteError::AlreadyExists(path.to_owned()));
        }
        let taken = |short: &[u8; 11]| {
            listing
                .items
                .iter()
                .enumerate()
                .any(|(index, item)| Some(index) != except && item.raw[..11] == short[..])
        };
        let stored = stored_name(name, &taken).ok_or(FatWriteError::DirectoryFull)?;
        if !stored.long && taken(&stored.short) {
            return Err(FatWriteError::AlreadyExists(path.to_owned()));
        }
        Ok(stored)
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
        if listing.dir == DirRef::Fixed {
            return Err(FatWriteError::RootDirectoryFull);
        }
        let per_cluster = self.slots_per_cluster();
        let missing = count.saturating_sub(listing.trailing_free(also_free));
        let clusters = missing.div_ceil(per_cluster);
        if listing.slots + clusters * per_cluster > MAX_DIR_SLOTS {
            return Err(FatWriteError::DirectoryFull);
        }
        Ok(clusters as u64)
    }

    /// Writes `count` zeroed clusters linked after the last one of `listing`.
    fn grow(&mut self, listing: &mut Listing, count: u64) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        let zero = vec![0; usize::try_from(self.geometry().cluster_bytes).unwrap_or(0)];
        let mut added = Vec::new();
        for _ in 0..count {
            let cluster = self.allocate()?;
            let offset = self.geometry().cluster_offset(cluster);
            self.write(offset, &zero)?;
            if let Some(&previous) = added.last() {
                self.fat_set(previous, cluster)?;
            }
            added.push(cluster);
        }
        let last = *listing
            .clusters
            .last()
            .ok_or(FatWriteError::Invalid(crate::n_!(
                "FAT folder without clusters"
            )))?;
        // The new clusters are zeroed (on the device) before they are linked.
        self.fat_set(last, added[0])?;
        listing.slots += added.len() * self.slots_per_cluster();
        listing.clusters.extend(added);
        self.flush_fat()?;
        Ok(())
    }

    /// Writes the entry `short` named `name` as `stored` into `listing`, in the
    /// first free run (growing the folder beforehand is the caller's job).
    fn write_entry(
        &mut self,
        listing: &Listing,
        name: &str,
        stored: &StoredName,
        mut short: [u8; ENTRY],
        also_free: Option<(usize, usize)>,
    ) -> Result<()> {
        short[..11].copy_from_slice(&stored.short);
        short[12] = stored.case_flags;
        let slots = if stored.long {
            long_slots(name, short_checksum(&stored.short))
        } else {
            Vec::new()
        };
        let count = slots.len() + 1;
        let start = listing
            .free_run(count, also_free)
            .ok_or(FatWriteError::DirectoryFull)?;
        let end = start + count;
        // A run past the end marker moves it behind the run first.
        if end > listing.end && end < listing.slots {
            let offset = self.slot_offset(listing, end);
            self.write(offset, &[0; ENTRY])?;
        }
        for (index, slot) in slots.iter().enumerate() {
            let offset = self.slot_offset(listing, start + index);
            self.write(offset, slot)?;
        }
        let offset = self.slot_offset(listing, end - 1);
        self.write(offset, &short)?;
        Ok(())
    }

    /// Marks the slots of `item` deleted: the short entry first.
    fn delete_entry(&mut self, listing: &Listing, item: &Item) -> Result<()> {
        let offset = self.slot_offset(listing, item.slot);
        self.write(offset, &[DELETED])?;
        for slot in item.first_slot..item.slot {
            let offset = self.slot_offset(listing, slot);
            self.write(offset, &[DELETED])?;
        }
        Ok(())
    }

    fn rewrite_entry(&mut self, listing: &Listing, item: &Item, raw: &[u8; ENTRY]) -> Result<()> {
        let offset = self.slot_offset(listing, item.slot);
        self.write(offset, raw)
    }

    fn slot_count(name: &str, stored: &StoredName) -> usize {
        if stored.long {
            name.encode_utf16().count().div_ceil(13) + 1
        } else {
            1
        }
    }

    // ----- operations ------------------------------------------------------

    /// Creates the folder `path` (its parent must exist), with `now` as its times.
    pub fn create_dir(&mut self, path: &str, now: SystemTime) -> Result<()> {
        let result = self.create_dir_inner(path, now);
        self.finish(result)
    }

    fn create_dir_inner(&mut self, path: &str, now: SystemTime) -> Result<()> {
        let (folder, mut listing, name) = self.parent(path)?;
        let full = self.check_limits(&folder, name, true, (0, 0))?;
        let stored = Self::new_name(&listing, name, &full, None)?;
        let count = Self::slot_count(name, &stored);
        let growth = self.growth(&listing, count, None)?;
        self.check_space(1 + growth)?;
        let mut entry = [0_u8; ENTRY];
        entry[11] = ATTR_DIRECTORY;
        set_created(&mut entry, now);
        set_accessed(&mut entry, now);
        set_modified(&mut entry, now);
        // The new folder's cluster: `.` and `..`, the rest zeroed.
        let cluster = self.allocate()?;
        let result = (|| {
            let mut data = vec![0; usize::try_from(self.geometry().cluster_bytes).unwrap_or(0)];
            let mut dot = entry;
            dot[..11].copy_from_slice(DOT);
            self.set_entry_cluster(&mut dot, cluster);
            let mut dot_dot = entry;
            dot_dot[..11].copy_from_slice(DOT_DOT);
            let parent = self.parent_value(folder.dir);
            self.set_entry_cluster(&mut dot_dot, parent);
            data[..ENTRY].copy_from_slice(&dot);
            data[ENTRY..2 * ENTRY].copy_from_slice(&dot_dot);
            let offset = self.geometry().cluster_offset(cluster);
            self.write(offset, &data)?;
            self.grow(&mut listing, growth)?;
            self.flush_fat()
        })();
        if let Err(error) = result {
            self.free_chain(cluster)?;
            return Err(error);
        }
        self.set_entry_cluster(&mut entry, cluster);
        self.write_entry(&listing, name, &stored, entry, None)
    }

    /// Writes the file `path` (its parent must exist) with the data `data` yields,
    /// and returns its size. `size`, when known, is checked against the free space
    /// before anything is written (the data may still turn out shorter or
    /// longer). The data goes to newly allocated clusters; on errors (also of
    /// `data`) and cancellation they are freed again and the volume is as before.
    /// Overwriting replaces the file's data, size and modification time and sets
    /// its archive bit; the old clusters are freed after the entry points at the
    /// new ones, so the volume needs room for both.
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
        if size.is_some_and(|size| size > MAX_FILE_SIZE) {
            return Err(FatWriteError::FileTooLarge);
        }
        let cluster_bytes = self.geometry().cluster_bytes;
        let needed = size.map_or(0, |size| size.div_ceil(cluster_bytes));
        let modified = options.modified.unwrap_or(options.now);
        if let Some(index) = listing.find(name) {
            let item = listing.items[index].clone();
            if item.raw[11] & ATTR_DIRECTORY != 0 {
                return Err(FatWriteError::IsADirectory(path.to_owned()));
            }
            if !options.overwrite {
                return Err(FatWriteError::AlreadyExists(path.to_owned()));
            }
            self.check_space(needed)?;
            let old = self.entry_cluster(&item.raw);
            let old_size = u32_at(&item.raw, 28);
            let (first, written) = self.write_data(data, cancel)?;
            let mut raw = item.raw;
            self.set_entry_cluster(&mut raw, first);
            set_u32(&mut raw, 28, u32::try_from(written).unwrap_or(0));
            raw[11] |= ATTR_ARCHIVE;
            set_modified(&mut raw, modified);
            set_accessed(&mut raw, options.now);
            self.rewrite_entry(&listing, &item, &raw)?;
            if old_size > 0 || self.geometry().valid_cluster(old) {
                self.free_chain(old)?;
            }
            return Ok(written);
        }
        let full = self.check_limits(&folder, name, false, (0, 0))?;
        let stored = Self::new_name(&listing, name, &full, None)?;
        let count = Self::slot_count(name, &stored);
        let growth = self.growth(&listing, count, None)?;
        self.check_space(needed + growth)?;
        self.grow(&mut listing, growth)?;
        let (first, written) = self.write_data(data, cancel)?;
        let mut entry = [0_u8; ENTRY];
        entry[11] = ATTR_ARCHIVE;
        set_created(&mut entry, options.now);
        set_accessed(&mut entry, options.now);
        set_modified(&mut entry, modified);
        self.set_entry_cluster(&mut entry, first);
        set_u32(&mut entry, 28, u32::try_from(written).unwrap_or(0));
        if let Err(error) = self.write_entry(&listing, name, &stored, entry, None) {
            if first != 0 {
                self.free_chain(first)?;
            }
            return Err(error);
        }
        Ok(written)
    }

    /// Streams `data` into new clusters and writes the FAT back; returns the
    /// first cluster (0 for no data) and the size. Frees the clusters on errors.
    fn write_data(&mut self, data: &mut dyn Read, cancel: &CancelToken) -> Result<(u32, u64)> {
        let mut first = 0;
        let mut last = 0;
        let mut size = 0_u64;
        let result = (|| {
            let cluster_bytes = usize::try_from(self.geometry().cluster_bytes).unwrap_or(0);
            let mut buffer = vec![0; cluster_bytes];
            loop {
                if cancel.is_cancelled() {
                    return Err(FatWriteError::Cancelled);
                }
                let filled = fill(data, &mut buffer).map_err(FatWriteError::Source)?;
                if filled == 0 {
                    break;
                }
                size += filled as u64;
                if size > MAX_FILE_SIZE {
                    return Err(FatWriteError::FileTooLarge);
                }
                buffer[filled..].fill(0);
                let cluster = self.allocate()?;
                if first == 0 {
                    first = cluster;
                } else {
                    self.fat_set(last, cluster)?;
                }
                last = cluster;
                let offset = self.geometry().cluster_offset(cluster);
                self.write(offset, &buffer)?;
                if filled < cluster_bytes {
                    break;
                }
            }
            self.flush_fat()
        })();
        match result {
            Ok(()) => Ok((first, size)),
            Err(error) => {
                if first != 0 {
                    self.free_chain(first)?;
                }
                Err(error)
            }
        }
    }

    /// Deletes the file `path`: its directory entry, then its clusters. Folders
    /// are [`FatWriteError::IsADirectory`]; the read-only attribute is not
    /// checked (that is the caller's policy).
    pub fn remove_file(&mut self, path: &str) -> Result<()> {
        let result = self.remove_inner(path, false);
        self.finish(result)
    }

    /// Deletes the empty folder `path` (only `.`, `..` and deleted entries).
    /// Deleting a tree is the caller's job: delete its contents first.
    pub fn remove_dir(&mut self, path: &str) -> Result<()> {
        let result = self.remove_inner(path, true);
        self.finish(result)
    }

    fn remove_inner(&mut self, path: &str, dir: bool) -> Result<()> {
        let (_, listing, index) = self.locate(path)?;
        let item = listing.items[index].clone();
        let is_dir = item.raw[11] & ATTR_DIRECTORY != 0;
        if is_dir && !dir {
            return Err(FatWriteError::IsADirectory(path.to_owned()));
        }
        if !is_dir && dir {
            return Err(FatWriteError::NotADirectory(path.to_owned()));
        }
        let cluster = self.entry_cluster(&item.raw);
        let has_chain = if is_dir {
            let contents = self.read_listing(DirRef::Chain(cluster))?;
            if !contents.items.is_empty() {
                return Err(FatWriteError::DirectoryNotEmpty(path.to_owned()));
            }
            true
        } else {
            u32_at(&item.raw, 28) > 0 || self.geometry().valid_cluster(cluster)
        };
        if has_chain {
            // Checked before the entry goes.
            self.chain(cluster)?;
        }
        self.delete_entry(&listing, &item)?;
        if has_chain {
            self.free_chain(cluster)?;
        }
        Ok(())
    }

    /// Renames or moves the file or folder `from` to `to` (whose parent must
    /// exist) inside the volume, keeping its data, times and attributes. An
    /// existing `to` is [`FatWriteError::AlreadyExists`] (unless it is `from`
    /// itself, as when only the case changes); a folder cannot move into itself.
    /// A moved folder's `..` entry is updated.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let result = self.rename_inner(from, to);
        self.finish(result)
    }

    fn rename_inner(&mut self, from: &str, to: &str) -> Result<()> {
        let (source_folder, source_listing, index) = self.locate(from)?;
        let item = source_listing.items[index].clone();
        let (target_folder, mut target_listing, name) = self.parent(to)?;
        let is_dir = item.raw[11] & ATTR_DIRECTORY != 0;
        let cluster = self.entry_cluster(&item.raw);
        let same_folder = source_folder.dir == target_folder.dir;
        if is_dir && target_folder.chain_of_folders.contains(&cluster) {
            return Err(FatWriteError::MoveIntoItself);
        }
        if same_folder && item.name == name {
            return Ok(());
        }
        let below = if is_dir {
            self.subtree_extent(cluster)?
        } else {
            (0, 0)
        };
        let full = self.check_limits(&target_folder, name, is_dir, below)?;
        let except = same_folder.then_some(index);
        let stored = Self::new_name(&target_listing, name, &full, except)?;
        let also_free = same_folder.then_some((item.first_slot, item.slot));
        let count = Self::slot_count(name, &stored);
        let growth = self.growth(&target_listing, count, also_free)?;
        self.check_space(growth)?;
        // `..` of a moved folder, checked before anything changes.
        let dot_dot = if is_dir && !same_folder {
            let mut raw = [0; ENTRY];
            let offset = self.geometry().cluster_offset(cluster) + ENTRY as u64;
            self.read(offset, &mut raw)?;
            if raw[..11] != DOT_DOT[..] {
                return Err(FatWriteError::Invalid(crate::n_!(
                    "FAT folder without a \"..\" entry"
                )));
            }
            Some((offset, raw))
        } else {
            None
        };
        self.grow(&mut target_listing, growth)?;
        let source_listing = if same_folder {
            &target_listing
        } else {
            &source_listing
        };
        self.delete_entry(source_listing, &item)?;
        self.write_entry(&target_listing, name, &stored, item.raw, also_free)?;
        if let Some((offset, mut raw)) = dot_dot {
            let parent = self.parent_value(target_folder.dir);
            self.set_entry_cluster(&mut raw, parent);
            self.write(offset, &raw)?;
        }
        Ok(())
    }

    /// The deepest folder nesting below the folder at `cluster` and the longest
    /// relative path (in bytes, with the leading `/`) of anything inside it.
    fn subtree_extent(&mut self, cluster: u32) -> Result<(usize, usize)> {
        let mut pending = VecDeque::from([(cluster, 0_usize, 0_usize)]);
        let mut visited = Visited::new();
        let (mut depth, mut bytes) = (0, 0);
        let mut records = 0_usize;
        while let Some((dir, dir_depth, dir_bytes)) = pending.pop_front() {
            if !visited.insert(dir) {
                return Err(FatWriteError::Unsafe(UnsafeVolume::CrossLinked));
            }
            let listing = self.read_listing(DirRef::Chain(dir))?;
            records = records.saturating_add(listing.end);
            if records > self.limits.max_records {
                return Err(FatWriteError::Invalid(crate::n_!(
                    "archive entry limit exceeded"
                )));
            }
            for item in &listing.items {
                let item_bytes = dir_bytes + 1 + item.name.len();
                bytes = bytes.max(item_bytes);
                if item.raw[11] & ATTR_DIRECTORY != 0 {
                    let child = self.entry_cluster(&item.raw);
                    if !self.geometry().valid_cluster(child) {
                        return Err(FatWriteError::Unsafe(UnsafeVolume::InvalidChain));
                    }
                    depth = depth.max(dir_depth + 1);
                    if depth > self.limits.max_depth {
                        return Err(FatWriteError::Invalid(crate::n_!(
                            "disk image folder nesting limit exceeded"
                        )));
                    }
                    pending.push_back((child, dir_depth + 1, item_bytes));
                }
            }
        }
        Ok((depth, bytes))
    }

    /// Sets the given times of the file or folder `path`.
    pub fn set_times(&mut self, path: &str, times: EntryTimes) -> Result<()> {
        let result = self.update_entry(path, &mut |raw| {
            if let Some(time) = times.modified {
                set_modified(raw, time);
            }
            if let Some(time) = times.created {
                set_created(raw, time);
            }
            if let Some(time) = times.accessed {
                set_accessed(raw, time);
            }
        });
        self.finish(result)
    }

    /// Sets the read-only, hidden, system and archive bits of `path` to those in
    /// `attributes` ([`ATTR_CHANGEABLE`]; other bits are ignored).
    pub fn set_attributes(&mut self, path: &str, attributes: u8) -> Result<()> {
        let result = self.update_entry(path, &mut |raw| {
            raw[11] = (raw[11] & !ATTR_CHANGEABLE) | (attributes & ATTR_CHANGEABLE);
        });
        self.finish(result)
    }

    fn update_entry(&mut self, path: &str, change: &mut dyn FnMut(&mut [u8; ENTRY])) -> Result<()> {
        let (_, listing, index) = self.locate(path)?;
        let item = &listing.items[index];
        let mut raw = item.raw;
        change(&mut raw);
        self.rewrite_entry(&listing, item, &raw)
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

/// Adds the 32-byte slots in `bytes` (the first is slot `first`) to `listing`;
/// `true` at the end marker.
fn parse(
    listing: &mut Listing,
    bytes: &[u8],
    first: usize,
    long: &mut LongName,
    run_start: &mut usize,
) -> bool {
    for (index, entry) in bytes.as_chunks::<ENTRY>().0.iter().enumerate() {
        let slot = first + index;
        if entry[0] == 0 {
            listing.end = slot;
            return true;
        }
        if entry[0] == DELETED {
            long.reset();
            listing.used.push(false);
            continue;
        }
        listing.used.push(true);
        let attributes = entry[11];
        if attributes == ATTR_LONG_NAME {
            if entry[0] & 0x40 != 0 {
                *run_start = slot;
            }
            long.slot(entry);
            continue;
        }
        let raw = &entry[..11];
        let long_name = long.take(raw);
        if attributes & ATTR_VOLUME != 0 || raw == DOT || raw == DOT_DOT {
            continue;
        }
        let first_slot = if long_name.is_some() {
            *run_start
        } else {
            slot
        };
        let mut plain = *entry;
        plain[12] = 0;
        let short = short_name(&plain);
        let name = long_name
            .filter(|name| is_safe_name(name))
            .unwrap_or_else(|| short_name(entry));
        listing.items.push(Item {
            name,
            short,
            raw: *entry,
            first_slot,
            slot,
        });
    }
    false
}

#[cfg(test)]
#[path = "write_tests.rs"]
mod tests;
