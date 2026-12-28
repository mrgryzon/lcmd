//! A bounded, read-only parser for ISO 9660 disc images with the Joliet and Rock
//! Ridge extensions, and recognition of UDF images.
//!
//! The image is hostile input. Every offset and length read from it is checked
//! against the image size before it is used; nothing is allocated by a declared
//! size (directories are read one 2048-byte sector at a time, file data is
//! streamed by [`ExtentReader`]); and the work is bounded:
//!
//! - each directory extent is read at most once (a directory referenced again,
//!   from its own subtree or anywhere else, is a loop and fails the scan), and the
//!   directory bytes read in total may not exceed the image size;
//! - directories nest at most [`Limits::max_depth`] levels below the root;
//! - at most [`Limits::max_records`] directory records are looked at;
//! - Rock Ridge continuation areas (`CE`) are followed at most
//!   [`MAX_CONTINUATIONS`] times per record, never to the same place twice, and
//!   their bytes in total may not exceed the image size;
//! - an entry path is at most [`MAX_PATH_BYTES`] long, and all paths together at
//!   most four times the image size plus 64 MiB (paths repeat their parents'
//!   names, so they could otherwise grow far beyond the image).
//!
//! Path tables are not used: the scan walks the directory records. Names are
//! taken from Rock Ridge (`NM`) when the primary tree has Rock Ridge, else from
//! the Joliet tree when there is one, else from the plain ISO 9660 names (without
//! the `;1` version and a trailing dot). Rock Ridge also gives permissions and
//! owners (`PX`), symbolic links (`SL`) and modification times (`TF`). Relocated
//! directories (`CL`/`RE`, used for trees deeper than eight levels) are shown in
//! their original place. Multi-extent files (more than 4 GiB, stored in several
//! extents) are read as one file.
//!
//! Names are checked here as single components (no `/`, NUL or control
//! characters, not empty, `.` or `..`); the archive index additionally applies
//! [`super::safe_path`] to the whole path and refuses duplicates.
use std::collections::{BinaryHeap, HashSet};
use std::io::{self, Read, Seek, SeekFrom};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::n_;
use crate::vfs::CancelToken;

pub mod bridge;
mod summary;
mod susp;

pub use summary::{IsoSummary, IsoTime, RootEntry, summarize};
use susp::SystemUse;

/// Bytes per logical sector of a CD/DVD image.
pub const SECTOR: u64 = 2048;
const SECTOR_BYTES: usize = 2048;
/// The first sector of the volume descriptor set (after the 32 KiB system area).
pub const DESCRIPTOR_START: u64 = 16;
/// How many volume descriptors are looked at at most.
pub const MAX_DESCRIPTORS: usize = 32;
/// Directories may nest this deep below the root by default.
pub const MAX_DEPTH: usize = 64;
/// Continuation areas followed per directory record.
pub const MAX_CONTINUATIONS: usize = 16;
/// Longest Rock Ridge name or symbolic link target accepted, in bytes.
pub const MAX_NAME_BYTES: usize = 1024;
/// Most extents of one (multi-extent) file.
pub const MAX_EXTENTS: usize = 4096;
/// Longest entry path, in bytes (as for every archive).
pub const MAX_PATH_BYTES: usize = 4096;
/// Entry paths may take this many bytes in total besides four times the image size.
const PATH_BUDGET_BASE: u64 = 64 * 1024 * 1024;

/// Shown for images that only have a UDF file system (or whose ISO 9660 tree is
/// only a stub, see [`bridge`]) when 7-Zip is not installed.
pub const UDF_NEEDS_TOOL_MESSAGE: &str = n_!("UDF images need 7-Zip installed (7zz, 7z or 7za)");

const STANDARD_ID: &[u8; 5] = b"CD001";
const TYPE_PRIMARY: u8 = 1;
const TYPE_SUPPLEMENTARY: u8 = 2;
const TYPE_TERMINATOR: u8 = 255;

const FLAG_DIRECTORY: u8 = 0x02;
const FLAG_ASSOCIATED: u8 = 0x04;
const FLAG_MULTI_EXTENT: u8 = 0x80;

/// File type bits of a Unix mode.
pub const S_IFMT: u32 = 0o170_000;
pub const S_IFREG: u32 = 0o100_000;
pub const S_IFDIR: u32 = 0o040_000;
pub const S_IFLNK: u32 = 0o120_000;

/// What the volume descriptors at sector 16 say the image is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscKind {
    /// An ISO 9660 primary volume descriptor ("CD001", maybe with a UDF bridge).
    Iso9660,
    /// A UDF volume recognition sequence (`BEA01`, `NSR02`/`NSR03`) without an
    /// ISO 9660 volume, or ([`disc_kind`] only) a UDF bridge whose ISO 9660 tree
    /// is only a stub ([`bridge`]).
    Udf,
}

/// Classifies the volume descriptors from sector 16 on, given as the type byte and
/// five-byte standard identifier of each sector (see [`descriptor_ids`]).
pub fn classify(descriptors: &[[u8; 6]]) -> Option<DiscKind> {
    if descriptors
        .first()
        .is_some_and(|first| &first[1..] == STANDARD_ID)
        && descriptors
            .iter()
            .take_while(|d| &d[1..] == STANDARD_ID && d[0] != TYPE_TERMINATOR)
            .any(|d| d[0] == TYPE_PRIMARY)
    {
        return Some(DiscKind::Iso9660);
    }
    has_udf(descriptors).then_some(DiscKind::Udf)
}

/// Whether the volume descriptors hold a UDF volume recognition sequence
/// (`BEA01`, then `NSR02` or `NSR03`), after ISO 9660 descriptors or not.
pub fn has_udf(descriptors: &[[u8; 6]]) -> bool {
    let mut extended = false;
    for descriptor in descriptors {
        match &descriptor[1..] {
            b"BEA01" => extended = true,
            b"NSR02" | b"NSR03" if extended => return true,
            b"TEA01" => extended = false,
            // ISO 9660 descriptors and other recognised standards may come first.
            b"CD001" | b"BOOT2" | b"CDW02" => {}
            _ => break,
        }
    }
    false
}

/// What the image in `reader` (`size` bytes, with the volume descriptors
/// `descriptors`, see [`descriptor_ids`]) is: [`classify`], except that a UDF
/// bridge whose ISO 9660 tree is only a stub is [`DiscKind::Udf`] (see
/// [`bridge::is_stub`]). Reads at most four more sectors, and only for UDF
/// bridges.
///
/// # Errors
/// Reading the image failed.
pub fn disc_kind<R: Read + Seek + ?Sized>(
    reader: &mut R,
    size: u64,
    descriptors: &[[u8; 6]],
) -> io::Result<Option<DiscKind>> {
    let kind = classify(descriptors);
    if kind == Some(DiscKind::Iso9660)
        && has_udf(descriptors)
        && bridge::is_stub(reader, size, descriptors)?
    {
        return Ok(Some(DiscKind::Udf));
    }
    Ok(kind)
}

/// The type byte and standard identifier of each of the first [`MAX_DESCRIPTORS`]
/// sectors from sector 16 on that lie inside an image of `size` bytes, up to the
/// first one that is neither an ISO 9660 nor a UDF volume recognition
/// descriptor (the UDF sequence of a bridge follows the ISO 9660 terminator).
pub fn descriptor_ids<R: Read + Seek + ?Sized>(
    reader: &mut R,
    size: u64,
) -> io::Result<Vec<[u8; 6]>> {
    let mut ids = Vec::new();
    for index in 0..MAX_DESCRIPTORS as u64 {
        let offset = (DESCRIPTOR_START + index) * SECTOR;
        if offset + 6 > size {
            break;
        }
        reader.seek(SeekFrom::Start(offset))?;
        let mut id = [0; 6];
        reader.read_exact(&mut id)?;
        let known = &id[1..] == STANDARD_ID
            || matches!(
                &id[1..],
                b"BEA01" | b"NSR02" | b"NSR03" | b"TEA01" | b"BOOT2" | b"CDW02"
            );
        ids.push(id);
        if !known {
            break;
        }
    }
    Ok(ids)
}

/// Whether the file at `path` is a disc image by its volume descriptors (not its
/// name), and which kind ([`disc_kind`]). Reads at most a few bytes of
/// [`MAX_DESCRIPTORS`] sectors, and up to four more sectors of UDF bridges.
pub fn probe_file(path: &std::path::Path) -> Option<DiscKind> {
    let mut file = std::fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    probe_reader(&mut file, size)
}

/// [`probe_file`] for any image `reader` of `size` bytes.
pub fn probe_reader<R: Read + Seek + ?Sized>(reader: &mut R, size: u64) -> Option<DiscKind> {
    let descriptors = descriptor_ids(reader, size).ok()?;
    disc_kind(reader, size, &descriptors).ok()?
}

/// Why a scan failed.
#[derive(Debug, thiserror::Error)]
pub enum IsoError {
    #[error("{0}")]
    Io(#[from] io::Error),
    /// The image is malformed or exceeds a limit; the text says how.
    #[error("{}", crate::i18n::gettext(.0))]
    Invalid(&'static str),
    #[error("{}", crate::i18n::gettext("disc image reading cancelled"))]
    Cancelled,
}

impl IsoError {
    /// Whether this is an I/O error of the underlying reader (rather than a
    /// malformed image or a cancellation).
    pub fn is_io(&self) -> bool {
        matches!(self, Self::Io(_))
    }
}

fn invalid(reason: &'static str) -> IsoError {
    IsoError::Invalid(reason)
}

/// Bounds of one scan.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Directory records looked at in total (entries, `.`/`..`, skipped ones).
    pub max_records: usize,
    /// Nesting of directories below the root.
    pub max_depth: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_records: 1_000_000,
            max_depth: MAX_DEPTH,
        }
    }
}

/// One contiguous run of file data in the image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Extent {
    /// Byte offset in the image.
    pub start: u64,
    /// Length in bytes.
    pub len: u64,
}

/// Which names the scan used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameSource {
    RockRidge,
    Joliet,
    Iso9660,
}

/// What the image says about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    /// The volume label (Joliet's when the image has a Joliet volume, else the
    /// primary one), without padding and control characters; `None` when empty.
    pub label: Option<String>,
    pub names: NameSource,
}

/// The kind of an [`IsoEntry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IsoEntryKind {
    Dir,
    /// A regular file stored in these extents, in order (bounds-checked, their
    /// lengths sum to the entry's size).
    File(Vec<Extent>),
    /// A Rock Ridge symbolic link and its target, as stored (never resolved).
    Symlink(String),
}

/// One entry of the image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsoEntry {
    /// The relative path, components joined with `/`, each a checked name.
    pub path: String,
    pub kind: IsoEntryKind,
    /// Data size in bytes (0 for directories and links).
    pub size: u64,
    /// Rock Ridge mode: file type and permission bits (reported, not applied).
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub modified: Option<SystemTime>,
    /// The file's data is zisofs-compressed (Rock Ridge `ZF`); it cannot be read.
    pub zisofs: bool,
}

/// A directory waiting to be read. Directories are read in the order of their
/// extents, so an image is mostly read front to back (cheap for images inside
/// compressed archives, whose readers seek backwards by starting over).
#[derive(PartialEq, Eq)]
struct Pending {
    extent: Extent,
    path: String,
    depth: usize,
}

impl Ord for Pending {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // `BinaryHeap` is a max-heap: the lowest offset first.
        other
            .extent
            .start
            .cmp(&self.extent.start)
            .then_with(|| other.path.cmp(&self.path))
    }
}

impl PartialOrd for Pending {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// The image being scanned: bounds-checked reads and the shared budgets.
struct Image<'a, R: ?Sized> {
    reader: &'a mut R,
    size: u64,
    cancel: &'a CancelToken,
    /// Directory and continuation bytes still allowed.
    directory_budget: u64,
    continuation_budget: u64,
    /// Bytes of entry paths still allowed: paths are built from the names of all
    /// parents, so a small image of many entries in one deep folder could
    /// otherwise make the index far larger than the image.
    path_budget: u64,
    records: usize,
    max_records: usize,
}

impl<R: Read + Seek + ?Sized> Image<'_, R> {
    fn check_cancelled(&self) -> Result<(), IsoError> {
        if self.cancel.is_cancelled() {
            Err(IsoError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Whether `len` bytes from `start` lie inside the image.
    fn contains(&self, start: u64, len: u64) -> bool {
        start.checked_add(len).is_some_and(|end| end <= self.size)
    }

    fn read_at(&mut self, offset: u64, buffer: &mut [u8]) -> Result<(), IsoError> {
        if !self.contains(offset, buffer.len() as u64) {
            return Err(invalid(crate::n_!(
                "disc image data lies outside the image"
            )));
        }
        self.reader.seek(SeekFrom::Start(offset))?;
        self.reader.read_exact(buffer)?;
        Ok(())
    }

    fn count_record(&mut self) -> Result<(), IsoError> {
        self.records += 1;
        if self.records > self.max_records {
            return Err(invalid(crate::n_!("archive entry limit exceeded")));
        }
        Ok(())
    }
}

fn u16_le(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_le(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// A parsed directory record (fields used by the scan).
struct Record<'a> {
    extent_sector: u64,
    data_len: u64,
    recorded: Option<SystemTime>,
    flags: u8,
    interleaved: bool,
    identifier: &'a [u8],
    system_use: &'a [u8],
}

/// Parses the directory record at the start of `bytes` (whose first byte is its
/// non-zero length and which holds the whole record).
fn parse_record(bytes: &[u8]) -> Result<Record<'_>, IsoError> {
    let len = usize::from(bytes[0]);
    if len < 34 || len > bytes.len() {
        return Err(invalid(crate::n_!(
            "malformed directory record in disc image"
        )));
    }
    let record = &bytes[..len];
    let name_len = usize::from(record[32]);
    if name_len == 0 || 33 + name_len > len {
        return Err(invalid(crate::n_!(
            "malformed directory record in disc image"
        )));
    }
    let extended = u64::from(record[1]);
    let extent_sector = u64::from(u32_le(record, 2)) + extended;
    let system_start = 33 + name_len + usize::from(name_len % 2 == 0);
    let mut time = [0; 7];
    time.copy_from_slice(&record[18..25]);
    Ok(Record {
        extent_sector,
        data_len: u64::from(u32_le(record, 10)),
        recorded: record_time(time),
        flags: record[25],
        interleaved: record[26] != 0 || record[27] != 0,
        identifier: &record[33..33 + name_len],
        system_use: record.get(system_start..).unwrap_or(&[]),
    })
}

/// The 7-byte time of a directory record.
fn record_time(bytes: [u8; 7]) -> Option<SystemTime> {
    if bytes[..6].iter().all(|&b| b == 0) {
        return None;
    }
    let offset = i64::from(i8::from_le_bytes([bytes[6]]));
    civil_time(
        1900 + i64::from(bytes[0]),
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        offset,
    )
}

/// The 17-byte time of volume descriptors and long-form Rock Ridge `TF` entries:
/// `YYYYMMDDHHMMSScc` in ASCII digits and an offset byte.
fn long_time(bytes: &[u8]) -> Option<SystemTime> {
    if bytes.len() < 17 || !bytes[..16].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let number = |range: std::ops::Range<usize>| {
        bytes[range]
            .iter()
            .fold(0_i64, |value, digit| value * 10 + i64::from(digit - b'0'))
    };
    let small = |range| u8::try_from(number(range)).ok();
    let year = number(0..4);
    if year == 0 {
        return None;
    }
    let offset = i64::from(i8::from_le_bytes([bytes[16]]));
    civil_time(
        year,
        small(4..6)?,
        small(6..8)?,
        small(8..10)?,
        small(10..12)?,
        small(12..14)?,
        offset,
    )
}

/// A UTC time from a calendar date and an offset in 15-minute units; `None` for
/// out-of-range fields.
fn civil_time(
    year: i64,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    offset_quarters: i64,
) -> Option<SystemTime> {
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
        || !(-48..=52).contains(&offset_quarters)
    {
        return None;
    }
    let year_shifted = year - i64::from(month <= 2);
    let era = year_shifted.div_euclid(400);
    let year_of_era = year_shifted - era * 400;
    let month = i64::from(month);
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let seconds =
        days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second)
            - offset_quarters * 900;
    if seconds >= 0 {
        UNIX_EPOCH.checked_add(Duration::from_secs(seconds.unsigned_abs()))
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()))
    }
}

/// Checks one name component: not empty, `.` or `..`, no `/`, NUL or control
/// characters.
fn checked_name(name: String) -> Result<String, IsoError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.chars().any(char::is_control)
    {
        return Err(invalid(crate::n_!("unsafe name in disc image")));
    }
    Ok(name)
}

/// Removes the `;1` version and one trailing dot of an ISO 9660 or Joliet name.
fn strip_version(mut name: String) -> String {
    if let Some(position) = name.find(';') {
        name.truncate(position);
    }
    if name.len() > 1 && name.ends_with('.') {
        name.pop();
    }
    name
}

/// A plain ISO 9660 name (d-characters; other bytes are read as Latin-1).
fn iso_name(identifier: &[u8]) -> String {
    strip_version(identifier.iter().map(|&b| char::from(b)).collect())
}

/// A Joliet name (UCS-2/UTF-16, big-endian; unpaired surrogates become U+FFFD).
fn joliet_name(identifier: &[u8]) -> String {
    let units = identifier
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_be_bytes(*pair));
    strip_version(
        char::decode_utf16(units)
            .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect(),
    )
}

fn clean_label(text: &str) -> Option<String> {
    let label: String = text
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned();
    (!label.is_empty()).then_some(label)
}

/// A volume descriptor's root directory: extent and size.
fn root_extent(descriptor: &[u8]) -> Result<Extent, IsoError> {
    let record = parse_record(&descriptor[156..190])?;
    if record.flags & FLAG_DIRECTORY == 0 {
        return Err(invalid(crate::n_!("disc image root is not a directory")));
    }
    Ok(Extent {
        start: record.extent_sector * SECTOR,
        len: record.data_len,
    })
}

fn is_joliet(descriptor: &[u8]) -> bool {
    matches!(&descriptor[88..91], b"%/@" | b"%/C" | b"%/E")
}

/// The tree a scan walks and how it names entries.
struct Tree {
    root: Extent,
    names: NameSource,
    /// Bytes to skip at the start of every System Use area (`SP`'s `LEN_SKP`).
    susp_skip: usize,
}

/// Reads the volume descriptors and the root of the primary tree: the tree to walk
/// and the volume's label.
fn read_volume<R: Read + Seek + ?Sized>(
    image: &mut Image<'_, R>,
) -> Result<(Tree, Volume), IsoError> {
    let mut primary = None;
    let mut joliet = None;
    let mut descriptor = vec![0; SECTOR_BYTES];
    let mut udf = Vec::new();
    for index in 0..MAX_DESCRIPTORS as u64 {
        image.check_cancelled()?;
        let offset = (DESCRIPTOR_START + index) * SECTOR;
        if !image.contains(offset, SECTOR) {
            break;
        }
        image.read_at(offset, &mut descriptor)?;
        let mut id = [0; 6];
        id.copy_from_slice(&descriptor[..6]);
        udf.push(id);
        if &descriptor[1..6] != STANDARD_ID {
            if !matches!(&descriptor[1..6], b"BEA01" | b"NSR02" | b"NSR03" | b"TEA01") {
                break;
            }
            continue;
        }
        match descriptor[0] {
            TYPE_PRIMARY if primary.is_none() => primary = Some(descriptor.clone()),
            TYPE_SUPPLEMENTARY if joliet.is_none() && is_joliet(&descriptor) => {
                joliet = Some(descriptor.clone());
            }
            TYPE_TERMINATOR => break,
            _ => {}
        }
    }
    let Some(primary) = primary else {
        return Err(invalid(if classify(&udf) == Some(DiscKind::Udf) {
            UDF_NEEDS_TOOL_MESSAGE
        } else {
            "not an ISO 9660 disc image"
        }));
    };
    if u16_le(&primary, 128) != 2048 {
        return Err(invalid(crate::n_!("unsupported disc image block size")));
    }
    let primary_root = root_extent(&primary)?;
    let rock_ridge = rock_ridge_skip(image, primary_root)?;
    let joliet_root = match &joliet {
        Some(descriptor) => Some(root_extent(descriptor)?),
        None => None,
    };
    let primary_label = clean_label(
        &primary[40..72]
            .iter()
            .map(|&b| char::from(b))
            .collect::<String>(),
    );
    let label = joliet
        .as_ref()
        .and_then(|descriptor| clean_label(&joliet_name(&descriptor[40..72])))
        .or(primary_label);
    let tree = match (rock_ridge, joliet_root) {
        (Some(skip), _) => Tree {
            root: primary_root,
            names: NameSource::RockRidge,
            susp_skip: skip,
        },
        (None, Some(root)) => Tree {
            root,
            names: NameSource::Joliet,
            susp_skip: 0,
        },
        (None, None) => Tree {
            root: primary_root,
            names: NameSource::Iso9660,
            susp_skip: 0,
        },
    };
    let names = tree.names;
    Ok((tree, Volume { label, names }))
}

/// `Some(LEN_SKP)` when the root's `.` record starts its System Use area with a
/// SUSP `SP` entry and announces Rock Ridge (an `ER` with a Rock Ridge identifier,
/// or Rock Ridge entries of its own).
fn rock_ridge_skip<R: Read + Seek + ?Sized>(
    image: &mut Image<'_, R>,
    root: Extent,
) -> Result<Option<usize>, IsoError> {
    if root.len < 34 || !image.contains(root.start, SECTOR.min(root.len)) {
        return Ok(None);
    }
    let mut sector = vec![0; usize::try_from(SECTOR.min(root.len)).unwrap_or(2048)];
    image.read_at(root.start, &mut sector)?;
    if sector[0] == 0 {
        return Ok(None);
    }
    let record = parse_record(&sector)?;
    let area = record.system_use;
    if area.len() < 7 || &area[..2] != b"SP" || area[2] < 7 || area[4..6] != [0xBE, 0xEF] {
        return Ok(None);
    }
    let skip = usize::from(area[6]);
    let info = SystemUse::parse(image, area)?;
    Ok(info.rock_ridge.then_some(skip))
}

/// Scans the image and hands every entry (except the root) to `visit`, parents
/// before their children. Returns what the image says about itself.
///
/// `reader` holds the image (`size` bytes); `limits` bound the work and `cancel`
/// stops it. Errors of `visit` stop the scan and are returned.
pub fn scan<R, E>(
    reader: &mut R,
    size: u64,
    limits: Limits,
    cancel: &CancelToken,
    visit: &mut dyn FnMut(IsoEntry) -> Result<(), E>,
) -> Result<Volume, E>
where
    R: Read + Seek + ?Sized,
    E: From<IsoError>,
{
    let mut image = Image {
        reader,
        size,
        cancel,
        directory_budget: size,
        continuation_budget: size,
        path_budget: size.saturating_mul(4).saturating_add(PATH_BUDGET_BASE),
        records: 0,
        max_records: limits.max_records,
    };
    let (tree, volume) = read_volume(&mut image)?;
    let mut pending = BinaryHeap::new();
    let mut visited = HashSet::new();
    queue_directory(
        &mut image,
        &mut pending,
        &mut visited,
        tree.root,
        String::new(),
        0,
        limits,
    )?;
    let mut sector = vec![0; SECTOR_BYTES];
    while let Some(directory) = pending.pop() {
        image.check_cancelled()?;
        let mut multi: Option<(Vec<u8>, IsoEntry, Vec<Extent>)> = None;
        let mut position = 0;
        while position < directory.extent.len {
            image.check_cancelled()?;
            let in_sector = position % SECTOR;
            if in_sector == 0 {
                let len = SECTOR.min(directory.extent.len - position);
                let len = usize::try_from(len)
                    .map_err(|_| invalid(crate::n_!("disc image too large")))?;
                image.read_at(directory.extent.start + position, &mut sector[..len])?;
                sector[len..].fill(0);
            }
            let at = usize::try_from(in_sector)
                .map_err(|_| invalid(crate::n_!("disc image too large")))?;
            let left_in_extent = directory.extent.len - position;
            let available = usize::try_from(left_in_extent.min(SECTOR - in_sector))
                .map_err(|_| invalid(crate::n_!("disc image too large")))?;
            let length = sector[at];
            if length == 0 {
                // The rest of the sector is padding: records never cross sectors.
                position += SECTOR - in_sector;
                continue;
            }
            if usize::from(length) > available {
                return Err(invalid(crate::n_!("malformed directory record in disc image")).into());
            }
            image.count_record()?;
            let bytes = sector[at..at + usize::from(length)].to_vec();
            position += u64::from(length);
            let record = parse_record(&bytes)?;
            if let Some(entry) = read_entry(
                &mut image,
                &tree,
                &directory,
                &record,
                &mut multi,
                &mut pending,
                &mut visited,
                limits,
            )? {
                visit(entry)?;
            }
        }
        if multi.is_some() {
            return Err(invalid(crate::n_!("incomplete multi-extent file in disc image")).into());
        }
    }
    Ok(volume)
}

/// Queues a directory once, after checking its extent, depth and the shared budget.
fn queue_directory<R: Read + Seek + ?Sized>(
    image: &mut Image<'_, R>,
    pending: &mut BinaryHeap<Pending>,
    visited: &mut HashSet<u64>,
    extent: Extent,
    path: String,
    depth: usize,
    limits: Limits,
) -> Result<(), IsoError> {
    if depth > limits.max_depth {
        return Err(invalid(crate::n_!(
            "disc image directory nesting limit exceeded"
        )));
    }
    if !image.contains(extent.start, extent.len) {
        return Err(invalid(crate::n_!(
            "disc image directory lies outside the image"
        )));
    }
    if !visited.insert(extent.start) {
        return Err(invalid(crate::n_!("disc image directory loop")));
    }
    image.directory_budget = image
        .directory_budget
        .checked_sub(extent.len)
        .ok_or(invalid(crate::n_!(
            "disc image directories exceed the image size"
        )))?;
    pending.push(Pending {
        extent,
        path,
        depth,
    });
    Ok(())
}

/// The entry of one directory record of `directory`, or `None` for `.`, `..`,
/// associated files, relocated directories, special files and the leading sections
/// of a multi-extent file (kept in `multi` until its last section).
#[allow(clippy::too_many_arguments)]
fn read_entry<R: Read + Seek + ?Sized>(
    image: &mut Image<'_, R>,
    tree: &Tree,
    directory: &Pending,
    record: &Record<'_>,
    multi: &mut Option<(Vec<u8>, IsoEntry, Vec<Extent>)>,
    pending: &mut BinaryHeap<Pending>,
    visited: &mut HashSet<u64>,
    limits: Limits,
) -> Result<Option<IsoEntry>, IsoError> {
    if record.identifier == [0] || record.identifier == [1] {
        if multi.is_some() {
            return Err(invalid(crate::n_!(
                "incomplete multi-extent file in disc image"
            )));
        }
        return Ok(None);
    }
    let start = record
        .extent_sector
        .checked_mul(SECTOR)
        .ok_or(invalid(crate::n_!(
            "disc image data lies outside the image"
        )))?;
    let extent = Extent {
        start,
        len: record.data_len,
    };
    // A later section of a multi-extent file: same identifier, next extent.
    if let Some((identifier, _, extents)) = multi.as_mut() {
        if identifier.as_slice() != record.identifier || record.flags & FLAG_DIRECTORY != 0 {
            return Err(invalid(crate::n_!(
                "incomplete multi-extent file in disc image"
            )));
        }
        if !image.contains(extent.start, extent.len) {
            return Err(invalid(crate::n_!(
                "disc image file lies outside the image"
            )));
        }
        if extents.len() >= MAX_EXTENTS {
            return Err(invalid(crate::n_!("too many extents in a disc image file")));
        }
        extents.push(extent);
        if record.flags & FLAG_MULTI_EXTENT != 0 {
            return Ok(None);
        }
        let Some((_, mut entry, extents)) = multi.take() else {
            return Ok(None);
        };
        entry.size = extents
            .iter()
            .try_fold(0_u64, |total, extent| total.checked_add(extent.len))
            .ok_or(invalid(crate::n_!("disc image file size overflow")))?;
        entry.kind = IsoEntryKind::File(extents);
        return Ok(Some(entry));
    }
    if record.flags & FLAG_ASSOCIATED != 0 {
        return Ok(None);
    }
    let rock = if tree.names == NameSource::RockRidge {
        let area = record.system_use.get(tree.susp_skip..).unwrap_or(&[]);
        Some(SystemUse::parse(image, area)?)
    } else {
        None
    };
    if rock.as_ref().is_some_and(|rock| rock.relocated) {
        // Shown where its `CL` placeholder is.
        return Ok(None);
    }
    let name = match (&rock, tree.names) {
        (
            Some(SystemUse {
                name: Some(name), ..
            }),
            _,
        ) => String::from_utf8_lossy(name).into_owned(),
        (_, NameSource::Joliet) => joliet_name(record.identifier),
        _ => iso_name(record.identifier),
    };
    let name = checked_name(name)?;
    let path = if directory.path.is_empty() {
        name
    } else {
        format!("{}/{name}", directory.path)
    };
    if path.len() > MAX_PATH_BYTES {
        return Err(invalid(crate::n_!("disc image path too long")));
    }
    image.path_budget = image
        .path_budget
        .checked_sub(path.len() as u64)
        .ok_or(invalid(crate::n_!(
            "disc image paths exceed the size limit"
        )))?;
    let mode = rock.as_ref().and_then(|rock| rock.mode);
    let mut entry = IsoEntry {
        path,
        kind: IsoEntryKind::Dir,
        size: 0,
        mode,
        uid: rock.as_ref().and_then(|rock| rock.uid),
        gid: rock.as_ref().and_then(|rock| rock.gid),
        modified: rock
            .as_ref()
            .and_then(|rock| rock.modified)
            .or(record.recorded),
        zisofs: rock.as_ref().is_some_and(|rock| rock.zisofs),
    };
    if let Some(child) = rock.as_ref().and_then(|rock| rock.child_link) {
        // A relocated directory: read its `.` record for the size.
        let start = child * SECTOR;
        let len = relocated_size(image, start)?;
        queue_directory(
            image,
            pending,
            visited,
            Extent { start, len },
            entry.path.clone(),
            directory.depth + 1,
            limits,
        )?;
        entry.mode = mode.map(|mode| mode & !S_IFMT | S_IFDIR);
        return Ok(Some(entry));
    }
    if record.flags & FLAG_DIRECTORY != 0 {
        if record.flags & FLAG_MULTI_EXTENT != 0 {
            return Err(invalid(crate::n_!(
                "malformed directory record in disc image"
            )));
        }
        queue_directory(
            image,
            pending,
            visited,
            extent,
            entry.path.clone(),
            directory.depth + 1,
            limits,
        )?;
        entry.mode = mode.map(|mode| mode & !S_IFMT | S_IFDIR);
        return Ok(Some(entry));
    }
    if let Some(target) = rock.as_ref().and_then(|rock| rock.symlink.clone()) {
        entry.mode = mode.map(|mode| mode & !S_IFMT | S_IFLNK);
        entry.kind = IsoEntryKind::Symlink(target);
        return Ok(Some(entry));
    }
    if mode.is_some_and(|mode| {
        let kind = mode & S_IFMT;
        kind != 0 && kind != S_IFREG
    }) {
        // Devices, FIFOs and sockets hold no data that could be read or copied.
        return Ok(None);
    }
    if record.interleaved {
        return Err(invalid(crate::n_!(
            "interleaved files in disc images are not supported"
        )));
    }
    if !image.contains(extent.start, extent.len) {
        return Err(invalid(crate::n_!(
            "disc image file lies outside the image"
        )));
    }
    entry.mode = mode.map(|mode| mode & !S_IFMT | S_IFREG);
    if record.flags & FLAG_MULTI_EXTENT != 0 {
        *multi = Some((record.identifier.to_vec(), entry, vec![extent]));
        return Ok(None);
    }
    entry.size = extent.len;
    entry.kind = IsoEntryKind::File(vec![extent]);
    Ok(Some(entry))
}

/// The data length of the `.` record of the directory at `start` (a Rock Ridge
/// `CL` target).
fn relocated_size<R: Read + Seek + ?Sized>(
    image: &mut Image<'_, R>,
    start: u64,
) -> Result<u64, IsoError> {
    let mut sector = vec![0; SECTOR_BYTES];
    image.directory_budget =
        image
            .directory_budget
            .checked_sub(SECTOR)
            .ok_or(invalid(crate::n_!(
                "disc image directories exceed the image size"
            )))?;
    image.read_at(start, &mut sector)?;
    if sector[0] == 0 {
        return Err(invalid(crate::n_!(
            "malformed relocated directory in disc image"
        )));
    }
    let record = parse_record(&sector)?;
    if record.identifier != [0] || record.flags & FLAG_DIRECTORY == 0 {
        return Err(invalid(crate::n_!(
            "malformed relocated directory in disc image"
        )));
    }
    if record.extent_sector * SECTOR != start {
        return Err(invalid(crate::n_!(
            "malformed relocated directory in disc image"
        )));
    }
    Ok(record.data_len)
}

/// Reads a file's extents one after another, positioning the reader at the start
/// of each. Fails with `UnexpectedEof` when the image ends early.
pub struct ExtentReader<R> {
    inner: R,
    extents: Vec<Extent>,
    index: usize,
    done: u64,
    positioned: bool,
}

impl<R: Read + Seek> ExtentReader<R> {
    pub fn new(inner: R, extents: Vec<Extent>) -> Self {
        Self {
            inner,
            extents,
            index: 0,
            done: 0,
            positioned: false,
        }
    }
}

impl<R: Read + Seek> Read for ExtentReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while let Some(extent) = self.extents.get(self.index) {
            let left = extent.len - self.done.min(extent.len);
            if left == 0 {
                self.index += 1;
                self.done = 0;
                self.positioned = false;
                continue;
            }
            if !self.positioned {
                let start = extent
                    .start
                    .checked_add(self.done)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad extent"))?;
                self.inner.seek(SeekFrom::Start(start))?;
                self.positioned = true;
            }
            let len = buffer
                .len()
                .min(usize::try_from(left).unwrap_or(usize::MAX));
            let count = self.inner.read(&mut buffer[..len])?;
            if count == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated disc image",
                ));
            }
            self.done += count as u64;
            return Ok(count);
        }
        Ok(0)
    }
}

/// The test image writer, shared by the unit tests of the crate.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[path = "../../../tests/support/iso_builder.rs"]
pub mod test_builder;

#[cfg(test)]
mod tests;
