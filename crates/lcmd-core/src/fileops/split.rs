//! Splitting a file into parts and joining the parts again, like Total
//! Commander's "Split file" and "Combine files".
//!
//! Everything here is GTK-free and streams through the [`Vfs`], so local files,
//! remote locations and archive members work alike and no file is ever held in
//! memory.
//!
//! # Files
//!
//! Splitting `name.ext` writes `name.ext.001`, `name.ext.002`, … (three digits,
//! more past 999) and `name.ext.crc`, a small text file in Total Commander's
//! format:
//!
//! ```text
//! filename=name.ext
//! size=123456
//! crc32=0A1B2C3D
//! ```
//!
//! With "create a checksum file" a `name.ext.sha256` of the original file is
//! written as well. Parts left by an earlier, longer split of the same file
//! (higher numbers that follow on) would be joined with the new ones: the job
//! names them ([`SplitReport`]), and removes nothing itself. [`find_join_set`] finds the parts of a set from any of its
//! files (a part, the `.crc` file); [`JoinFiles`] joins them and compares the
//! result with the size and CRC-32 of the `.crc` file and the SHA-256 of the
//! `.sha256` file when they exist.
//!
//! A `.crc` file is untrusted input: the name in it must be a plain file name
//! ([`parse_crc_file`] refuses path separators and `..`).

use std::collections::HashSet;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use crate::checksum::{self, Algorithm, Hasher, child_location, file_name};
use crate::fileops::fault::{self, Point};
use crate::i18n::{Fill, gettext, ngettext};
use crate::jobs::FailureText;
use crate::jobs::{
    Answer, ConflictPolicy, JobCtx, JobError, JobKind, JobProgress, Operation, Outcome, Plan,
};
use crate::ops::Compared;
use crate::policy::FsOperation;
use crate::unfinished::Unfinished;
use crate::vfs::{CancelToken, Vfs, WriteOpts, mode_while_written};
use crate::{Location, VfsError};

/// The most parts a split may produce (a part size of a few bytes for a large
/// file would fill the folder).
pub const MAX_PARTS: u64 = 99_999;

/// The largest `.crc` file that is read.
pub const MAX_CRC_FILE_BYTES: u64 = 16 * 1024;

const BUFFER: usize = 256 * 1024;

/// The extension of the size and CRC file.
pub const CRC_EXTENSION: &str = "crc";

/// The extension of the optional SHA-256 file.
pub const SHA256_EXTENSION: &str = "sha256";

// ----------------------------------------------------------------------------
// Part sizes and names

/// Units of the custom part size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeUnit {
    KiB,
    MiB,
    GiB,
    Kb,
    Mb,
    Gb,
}

impl SizeUnit {
    pub const ALL: [Self; 6] = [
        Self::KiB,
        Self::MiB,
        Self::GiB,
        Self::Kb,
        Self::Mb,
        Self::Gb,
    ];

    /// The number of bytes in one unit.
    #[must_use]
    pub fn bytes(self) -> u64 {
        match self {
            Self::KiB => 1 << 10,
            Self::MiB => 1 << 20,
            Self::GiB => 1 << 30,
            Self::Kb => 1_000,
            Self::Mb => 1_000_000,
            Self::Gb => 1_000_000_000,
        }
    }

    /// The label, as in the dialog.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::KiB => "KiB",
            Self::MiB => "MiB",
            Self::GiB => "GiB",
            Self::Kb => "KB",
            Self::Mb => "MB",
            Self::Gb => "GB",
        }
    }
}

/// The part size of `count` of `unit`; `None` for zero or an overflow.
#[must_use]
pub fn custom_part_size(count: u64, unit: SizeUnit) -> Option<u64> {
    count.checked_mul(unit.bytes()).filter(|bytes| *bytes > 0)
}

/// The preset part sizes, in bytes: floppy disk, 100 MB, CD-R 650 and 700 MB,
/// the largest file FAT32 holds, DVD. The first element of each pair is a
/// stable identifier.
pub const PRESETS: [(&str, u64); 6] = [
    ("floppy", 1_457_664),
    ("100mb", 100 * 1024 * 1024),
    ("cd650", 650 * 1024 * 1024),
    ("cd700", 700 * 1024 * 1024),
    ("fat32", 4095 * 1024 * 1024),
    ("dvd", 4_700_000_000),
];

/// How many parts a file of `total` bytes gets with parts of `part_size`: an
/// empty file gets one empty part so that joining reproduces it. `None` when the
/// part size is zero or the count would exceed [`MAX_PARTS`].
#[must_use]
pub fn part_count(total: u64, part_size: u64) -> Option<u64> {
    if part_size == 0 {
        return None;
    }
    let count = total.div_ceil(part_size).max(1);
    (count <= MAX_PARTS).then_some(count)
}

/// The size of part `index` (0-based) of a file of `total` bytes.
#[must_use]
pub fn part_len(total: u64, part_size: u64, index: u64) -> u64 {
    let start = index.saturating_mul(part_size);
    total.saturating_sub(start).min(part_size)
}

/// The name of part `number` (1-based) of `base`: `base.001`.
#[must_use]
pub fn part_name(base: &str, number: u64) -> String {
    format!("{base}.{number:03}")
}

/// The part number of `name` when it is a part of `base` (`base.001`, no extra
/// leading zeros), else `None`.
#[must_use]
pub fn part_number(base: &str, name: &str) -> Option<u64> {
    let digits = name.strip_prefix(base)?.strip_prefix('.')?;
    if digits.len() < 3 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number: u64 = digits.parse().ok()?;
    (number >= 1 && part_name(base, number) == name).then_some(number)
}

/// Splits a part name into its base and part number: `a.zip.002` gives
/// `("a.zip", 2)`.
#[must_use]
pub fn split_part_name(name: &str) -> Option<(&str, u64)> {
    let (base, digits) = name.rsplit_once('.')?;
    if base.is_empty() {
        return None;
    }
    let number = part_number(base, name)?;
    debug_assert_eq!(digits.parse::<u64>().ok(), Some(number));
    Some((base, number))
}

// ----------------------------------------------------------------------------
// The size and CRC file

/// What a `.crc` file says about the original file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CrcInfo {
    /// The name of the original file.
    pub file_name: Option<String>,
    pub size: Option<u64>,
    pub crc32: Option<u32>,
}

/// Why a `.crc` file cannot be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CrcError {
    #[error(
        "{}",
        crate::i18n::gettext("the file names neither a size nor a CRC-32")
    )]
    Empty,
    #[error(
        "{}",
        crate::i18n::gettext("the file name in the file is not a plain file name")
    )]
    UnsafeName,
    #[error("{}", crate::i18n::gettext("the value of {key} is not valid").fill(&[("key", .0)]))]
    BadValue(&'static str),
}

impl CrcError {
    /// The message for the user.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Empty => gettext("it lists neither a size nor a CRC-32"),
            Self::UnsafeName => gettext("the file name in it contains a folder"),
            Self::BadValue(key) => {
                // Translators: {key} is a field name of the .crc file such as "size".
                gettext("the value of {key} is not valid").fill(&[("key", key)])
            }
        }
    }
}

/// Whether `name` is a plain file name: not empty, not `.` or `..`, no path
/// separator (either kind), no drive colon, no control characters.
#[must_use]
pub fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
}

/// The CRC-32 of `data`.
#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

/// The text of the `.crc` file for the original file `name`.
#[must_use]
pub fn crc_file_text(name: &str, size: u64, crc32: u32) -> String {
    format!("filename={name}\nsize={size}\ncrc32={crc32:08X}\n")
}

/// Reads the text of a `.crc` file. Tolerant: any case of the keys, spaces
/// around `=`, CRLF or LF, a byte order mark, `[section]` lines, comment lines
/// (`;` or `#`) and unknown keys are accepted; the CRC may have a `0x` prefix.
///
/// # Errors
/// [`CrcError`] when it names neither size nor CRC, or a value is invalid, or
/// the file name is not a plain file name (the file is untrusted).
pub fn parse_crc_file(text: &str) -> Result<CrcInfo, CrcError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut info = CrcInfo::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with([';', '#', '[']) {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "filename" | "file" | "name" => {
                if !is_plain_file_name(value) {
                    return Err(CrcError::UnsafeName);
                }
                info.file_name = Some(value.to_owned());
            }
            "size" => {
                info.size = Some(value.parse().map_err(|_| CrcError::BadValue("size"))?);
            }
            "crc32" | "crc" => {
                let digits = value
                    .strip_prefix("0x")
                    .or_else(|| value.strip_prefix("0X"))
                    .unwrap_or(value);
                if digits.is_empty() || digits.len() > 8 {
                    return Err(CrcError::BadValue("crc32"));
                }
                info.crc32 =
                    Some(u32::from_str_radix(digits, 16).map_err(|_| CrcError::BadValue("crc32"))?);
            }
            _ => {}
        }
    }
    if info.size.is_none() && info.crc32.is_none() {
        return Err(CrcError::Empty);
    }
    Ok(info)
}

// ----------------------------------------------------------------------------
// Finding the parts

/// The files of a set of parts, found by name in one folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinSet {
    /// The name the parts share, without the number: `a.zip` for `a.zip.001`.
    pub base: String,
    /// The part file names in order.
    pub parts: Vec<String>,
    /// The `.crc` file, when the folder has one.
    pub crc_file: Option<String>,
    /// The `.sha256` file of the original, when the folder has one.
    pub sha256_file: Option<String>,
}

/// Why the parts cannot be joined.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum JoinError {
    #[error("{}", crate::i18n::gettext("not a part of a split file: {name}").fill(&[("name", .0)]))]
    NotAPart(String),
    #[error("{}", crate::i18n::gettext("the selection belongs to different files"))]
    Mixed,
    #[error("{}", crate::i18n::gettext("parts are missing"))]
    Missing {
        base: String,
        /// The missing part numbers (at most [`MAX_LISTED_MISSING`]).
        numbers: Vec<u64>,
    },
}

/// How many missing parts an error lists.
pub const MAX_LISTED_MISSING: usize = 1000;

impl JoinError {
    /// The message for the user.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::NotAPart(name) => {
                // Translators: {name} is a file name.
                gettext("{name} is not a part of a split file (.001, .002, …) or its .crc file")
                    .fill(&[("name", name)])
            }
            Self::Mixed => gettext("The selected files are parts of different files"),
            Self::Missing { base, numbers } => {
                let listed: Vec<String> = numbers
                    .iter()
                    .take(8)
                    .map(|number| part_name(base, *number))
                    .collect();
                let more = numbers.len().saturating_sub(listed.len());
                let mut text = listed.join(", ");
                if more > 0 {
                    text.push_str(&ngettext("… and 1 more", "… and {n} more", more as u64));
                }
                ngettext(
                    "A part is missing: {parts}",
                    "Parts are missing: {parts}",
                    numbers.len() as u64,
                )
                .fill(&[("parts", &text)])
            }
        }
    }
}

/// Whether `name` can start a join: a part (`a.zip.001`) or a `.crc` file.
#[must_use]
pub fn is_part_or_crc_name(name: &str) -> bool {
    split_part_name(name).is_some()
        || name
            .strip_suffix(&format!(".{CRC_EXTENSION}"))
            .is_some_and(|stem| !stem.is_empty())
}

/// The base name a selected file belongs to: a part gives its base, a `.crc`
/// file the name without the extension.
fn base_of(selected: &str, names: &HashSet<&str>) -> Result<String, JoinError> {
    if let Some((base, _)) = split_part_name(selected) {
        return Ok(base.to_owned());
    }
    if let Some(stem) = selected
        .strip_suffix(&format!(".{CRC_EXTENSION}"))
        .filter(|stem| !stem.is_empty())
    {
        // `a.zip.crc` goes with `a.zip.001`; Total Commander's `a.crc` with `a.001`.
        if names.contains(part_name(stem, 1).as_str()) {
            return Ok(stem.to_owned());
        }
    }
    Err(JoinError::NotAPart(selected.to_owned()))
}

/// Finds the set of parts that the selected file names belong to among the
/// `names` of the folder: the parts must be numbered consecutively from 001.
///
/// # Errors
/// [`JoinError`] when a name is not a part or a `.crc` file, the selection mixes
/// sets, or parts are missing (a gap, or no `.001`).
pub fn find_join_set(selected: &[String], names: &[String]) -> Result<JoinSet, JoinError> {
    let all: HashSet<&str> = names.iter().map(String::as_str).collect();
    let mut base: Option<String> = None;
    for name in selected {
        let found = base_of(name, &all)?;
        match &base {
            Some(base) if *base != found => return Err(JoinError::Mixed),
            _ => base = Some(found),
        }
    }
    let base = base.ok_or_else(|| JoinError::NotAPart(String::new()))?;
    let present: HashSet<u64> = names
        .iter()
        .filter_map(|name| part_number(&base, name))
        .collect();
    let last = present.iter().copied().max().unwrap_or(0);
    let missing: Vec<u64> = (1..=last)
        .filter(|number| !present.contains(number))
        .take(MAX_LISTED_MISSING)
        .collect();
    if last == 0 {
        return Err(JoinError::Missing {
            base,
            numbers: vec![1],
        });
    }
    if !missing.is_empty() {
        return Err(JoinError::Missing {
            base,
            numbers: missing,
        });
    }
    let sidecar = |extension: &str, strip: bool| -> Option<String> {
        let stem = if strip {
            base.rsplit_once('.')
                .map(|(stem, _)| stem)
                .filter(|stem| !stem.is_empty())?
        } else {
            base.as_str()
        };
        let name = format!("{stem}.{extension}");
        all.contains(name.as_str()).then_some(name)
    };
    Ok(JoinSet {
        crc_file: sidecar(CRC_EXTENSION, false).or_else(|| sidecar(CRC_EXTENSION, true)),
        sha256_file: sidecar(SHA256_EXTENSION, false),
        parts: (1..=last).map(|number| part_name(&base, number)).collect(),
        base,
    })
}

// ----------------------------------------------------------------------------
// Splitting

/// A CRC-32 together with an optional SHA-256, updated over the same data.
struct Digests {
    crc: crc32fast::Hasher,
    sha256: Option<Hasher>,
}

impl Digests {
    fn new(sha256: bool) -> Self {
        Self {
            crc: crc32fast::Hasher::new(),
            sha256: sha256.then(|| Hasher::new(Algorithm::Sha256)),
        }
    }

    fn update(&mut self, data: &[u8]) {
        self.crc.update(data);
        if let Some(hasher) = &mut self.sha256 {
            hasher.update(data);
        }
    }
}

/// Reads up to `buffer.len()` bytes, until the end of the input.
pub(crate) fn fill(input: &mut dyn Read, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match input.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

pub(crate) fn io_error(location: &Location, error: std::io::Error) -> VfsError {
    VfsError::from_io(&location.to_string(), error)
}

pub(crate) fn path_of(location: &Location) -> &std::path::Path {
    match location {
        Location::Local(path) => path,
        _ => std::path::Path::new(""),
    }
}

/// The permission bits of the source `location`, whose stat is `entry`, when
/// they mean something: what is made from it gets no others. A local link
/// stands for what it leads to; where that cannot be told, the source counts
/// as private.
pub(crate) fn source_mode(location: &Location, entry: &crate::Entry) -> Option<u32> {
    if !matches!(entry.kind, crate::EntryKind::Symlink { .. }) {
        return entry.attrs.unix_mode;
    }
    #[cfg(unix)]
    if let Location::Local(path) = location {
        use std::os::unix::fs::PermissionsExt;
        let Ok(target) = std::fs::canonicalize(path) else {
            return Some(0o600);
        };
        if !crate::LocalVfs::keeps_unix_modes(&target) {
            return None;
        }
        return Some(std::fs::metadata(&target).map_or(0o600, |found| found.permissions().mode()));
    }
    let _ = location;
    Some(0o600)
}

/// The bits both `left` and `right` have; `None` stands for no limit.
pub(crate) fn narrower(left: Option<u32>, right: Option<u32>) -> Option<u32> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left & right),
        (left, right) => left.or(right),
    }
}

/// Writes the small file `location` whole; `replace` and `source` as in
/// [`Staged::for_target`].
pub(crate) fn write_text(
    ctx: &JobCtx,
    location: &Location,
    text: &str,
    replace: bool,
    source: Option<u32>,
) -> Result<(), VfsError> {
    let staged = Staged::for_target(ctx, location, replace, source)?;
    let mut output = staged.open(ctx)?;
    let written = fault::hit(Point::Write, path_of(&staged.written))
        .and_then(|()| output.write_all(text.as_bytes()))
        .and_then(|()| output.flush())
        .map_err(|error| io_error(location, error))
        .and_then(|()| {
            drop(output);
            staged.keep_mode(ctx, false);
            staged.commit(ctx)
        });
    if written.is_err() {
        staged.discard(ctx);
    }
    written
}

/// The error of a name that was free and is taken by now.
fn taken(location: &Location) -> VfsError {
    io_error(location, std::io::ErrorKind::AlreadyExists.into())
}

pub(crate) fn exists(vfs: &dyn Vfs, location: &Location, cancel: &CancelToken) -> bool {
    vfs.stat_with_cancel(location, cancel).is_ok()
}

/// Reads a small text file through the VFS (at most [`MAX_CRC_FILE_BYTES`]).
fn read_small(
    vfs: &dyn Vfs,
    location: &Location,
    cancel: &CancelToken,
) -> Result<String, VfsError> {
    let mut input = vfs.open_read_with_cancel(location, cancel)?;
    let mut bytes = Vec::new();
    input
        .by_ref()
        .take(MAX_CRC_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| io_error(location, error))?;
    if bytes.len() as u64 > MAX_CRC_FILE_BYTES {
        return Err(VfsError::Io {
            location: location.to_string(),
            source: std::io::Error::other(gettext("file is too large")),
        });
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// What to do with a name that exists already, after the answer to the question.
pub(crate) enum Resolution {
    /// Write to this location (the same, or a renamed one).
    Write(Location),
    Skip,
    Abort,
}

/// A file that is written under a partial name beside its target and takes the
/// target's name only when it is complete: Cancel, a failure or a kill neither
/// loses what was there nor leaves half a file under the name. On a server only
/// a file that replaces another goes that way.
pub(crate) struct Staged {
    pub(crate) target: Location,
    /// Where to write.
    pub(crate) written: Location,
    pub(crate) replacing: bool,
    /// The permissions of the replaced file: a private file does not become
    /// readable for others. Where they cannot be set (a server, Windows) the
    /// new file is like any other.
    mode: Option<u32>,
    /// What a local file is created with, before the umask: nobody can open it
    /// whom the replaced file or the source is closed to.
    create: Option<u32>,
    /// Nothing is to be at the target.
    free: bool,
    _unfinished: Unfinished,
}

impl Staged {
    /// `replace`: what is at `target` may be replaced. Else nothing was there,
    /// and what is there by now is an error. `source` are the permission bits
    /// of what the file is made from ([`source_mode`]): a local file gets none
    /// beyond them, and none to run it.
    pub(crate) fn for_target(
        ctx: &JobCtx,
        target: &Location,
        replace: bool,
        source: Option<u32>,
    ) -> Result<Self, VfsError> {
        let vfs = ctx.registry.resolve(target);
        let there = matches!(target, Location::Local(_) | Location::Remote { .. })
            .then(|| vfs.stat_with_cancel(target, &ctx.cancel).ok())
            .flatten();
        if !replace && there.is_some() {
            return Err(taken(target));
        }
        let replaced = there.filter(|entry| !entry.is_dir());
        let replacing = replaced.is_some();
        let mode = replaced
            .filter(|entry| matches!(entry.kind, crate::EntryKind::File))
            .and_then(|entry| entry.attrs.unix_mode);
        let limit = source
            .filter(|_| matches!(target, Location::Local(_)))
            .map(mode_while_written);
        let mode = mode.map(|mode| limit.map_or(mode, |limit| mode & limit));
        let written = if replacing || matches!(target, Location::Local(_)) {
            crate::ops::temporary_remote_sibling(target, &*vfs, ctx)?
        } else {
            target.clone()
        };
        let unfinished = if written == *target {
            Unfinished::default()
        } else {
            crate::unfinished::part(&written)
        };
        Ok(Self {
            target: target.clone(),
            written,
            replacing,
            mode,
            create: mode.or(limit),
            free: !replace,
            _unfinished: unfinished,
        })
    }

    /// Gives the complete file its name.
    pub(crate) fn commit(&self, ctx: &JobCtx) -> Result<(), VfsError> {
        if self.written == self.target {
            return Ok(());
        }
        self.name(ctx, &self.target, self.free)
    }

    /// Gives the complete file the name `target`, where nothing is to be when
    /// it is `free`.
    fn name(&self, ctx: &JobCtx, target: &Location, free: bool) -> Result<(), VfsError> {
        let vfs = ctx.registry.resolve(target);
        fault::hit(Point::Rename, path_of(&self.written))
            .map_err(|error| io_error(target, error))?;
        // A server is not asked once more.
        if free && let (Location::Local(from), Location::Local(to)) = (&self.written, target) {
            if vfs.native_paths() {
                return crate::ops::in_place::rename_new(from, to)
                    .map_err(|error| io_error(target, error));
            }
            return vfs.rename_new(&self.written, target);
        }
        crate::ops::move_into_place(&*vfs, &self.written, target, ctx)?;
        if self.replacing && *target == self.target {
            ctx.replaced(target);
        }
        Ok(())
    }

    /// Removes what was written, after a failure.
    pub(crate) fn discard(&self, ctx: &JobCtx) {
        let removed = ctx
            .registry
            .resolve(&self.written)
            .remove(&self.written, false);
        if removed.is_err_and(|error| !error.is_not_found()) {
            crate::unfinished::left(&self.written);
        }
    }

    /// Creates the file to write to.
    pub(crate) fn open(&self, ctx: &JobCtx) -> Result<Box<dyn Write + Send>, VfsError> {
        let vfs = ctx.registry.resolve(&self.written);
        let output = match self.create {
            Some(mode) if matches!(self.written, Location::Local(_)) => {
                vfs.open_new_with_mode(&self.written, Some(mode), &ctx.cancel)?
            }
            _ => vfs.open_write_with_cancel(&self.written, WriteOpts, &ctx.cancel)?,
        };
        self.keep_mode(ctx, true);
        Ok(output)
    }

    /// Call once right after creating the file and once when it is complete:
    /// a local file is private from the start, a server may have it only at
    /// the end.
    pub(crate) fn keep_mode(&self, ctx: &JobCtx, created: bool) {
        if matches!(self.written, Location::Local(_)) == created
            && let Some(mode) = self.mode
        {
            let _ = ctx
                .registry
                .resolve(&self.written)
                .set_permissions(&self.written, mode & 0o777);
        }
    }
}

/// Answers conflicts for one job, remembering "apply to all".
pub(crate) struct Conflicts {
    apply_all: Option<Answer>,
}

impl Conflicts {
    pub(crate) fn new() -> Self {
        Self { apply_all: None }
    }

    /// Whether every file that is there is to be replaced, so also one that
    /// comes to be there later.
    fn overwrites(&self, ctx: &JobCtx) -> bool {
        match &self.apply_all {
            Some(answer) => matches!(answer, Answer::Overwrite),
            None => ctx.conflict_policy == ConflictPolicy::Overwrite,
        }
    }

    /// The answer for `target`, which exists. `allow_rename` false: a rename
    /// answer skips (part names cannot change).
    pub(crate) fn resolve(
        &mut self,
        ctx: &JobCtx,
        source: &Location,
        target: &Location,
        allow_rename: bool,
    ) -> Resolution {
        let entry = ctx.registry.resolve(source).stat(source).ok();
        let new = Compared {
            is_dir: false,
            // What is written from `source` has a size of its own.
            size: None,
            modified: entry.as_ref().and_then(|entry| entry.modified),
        };
        let shown = entry.map(|entry| crate::ops::metadata_text(entry.size, entry.modified, false));
        self.resolve_new(ctx, source, target, allow_rename, &new, shown)
    }

    /// [`Self::resolve`] for a new file of which `new` is known, described in
    /// the question by `shown`.
    pub(crate) fn resolve_new(
        &mut self,
        ctx: &JobCtx,
        source: &Location,
        target: &Location,
        allow_rename: bool,
        new: &Compared,
        shown: Option<String>,
    ) -> Resolution {
        let vfs = ctx.registry.resolve(target);
        let answer = self
            .apply_all
            .clone()
            .unwrap_or_else(|| match ctx.conflict_policy {
                ConflictPolicy::Ask | ConflictPolicy::SkipSame => ctx.ask_conflict(
                    source.clone(),
                    target.clone(),
                    shown,
                    crate::ops::metadata_summary_with_vfs(target, vfs.as_ref()),
                ),
                ConflictPolicy::Overwrite => Answer::Overwrite,
                policy => policy.answer().map_or(Answer::Abort, Answer::plain),
            });
        let answer = if let Answer::ApplyToAll(inner) = answer {
            self.apply_all = Some(*inner.clone());
            *inner
        } else {
            answer
        };
        match answer {
            Answer::Overwrite | Answer::Retry => Resolution::Write(target.clone()),
            // "If newer", "if smaller" and "if larger" hold to their rule; a
            // size that is not known does not meet the last two.
            Answer::OverwriteOlder | Answer::OverwriteSmaller | Answer::OverwriteLarger => {
                let allowed = (new.size.is_some() || matches!(answer, Answer::OverwriteOlder))
                    && vfs.stat(target).is_ok_and(|old| {
                        let old = Compared {
                            is_dir: old.is_dir(),
                            size: old.size,
                            modified: old.modified,
                        };
                        !old.is_dir && crate::ops::rule_allows(&answer, new, &old)
                    });
                if allowed {
                    Resolution::Write(target.clone())
                } else {
                    Resolution::Skip
                }
            }
            Answer::Abort
            | Answer::Delete
            | Answer::CopyTargets
            | Answer::TargetOwner
            | Answer::OriginalOwner
            | Answer::Password(_) => Resolution::Abort,
            Answer::Rename(name) if allow_rename => {
                let renamed = if name.is_empty() {
                    crate::ops::auto_rename(target, vfs.as_ref())
                } else {
                    crate::ops::rename_sibling(target, &name)
                };
                renamed.map_or(Resolution::Skip, Resolution::Write)
            }
            // A part cannot get another name: the numbering is the format.
            Answer::Skip
            // It is offered for split parts by no question.
            | Answer::SkipSame
            | Answer::Rename(_)
            | Answer::RenameExisting(_)
            | Answer::Resume
            | Answer::ApplyToAll(_) => Resolution::Skip,
        }
    }
}

/// What splitting found out about the target folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SplitReport {
    /// The parts of an earlier, longer split of the same name, which follow on
    /// the new ones: combining would use them.
    pub stale: Vec<Location>,
}

/// The report of a split, shared with the app (filled when the job is done).
pub type SharedSplitReport = Arc<Mutex<SplitReport>>;

/// Cuts a file into parts (a job). See the module documentation for the files.
pub struct SplitFile {
    pub source: Location,
    /// The folder the parts go to.
    pub target_dir: Location,
    pub part_size: u64,
    /// Also write `<name>.sha256` of the original.
    pub checksum_file: bool,
    make_folder: bool,
    size: u64,
    report: SharedSplitReport,
}

/// Creates `folder`, with its missing parents, when it does not exist: the
/// folder typed as the target of a split, a join, an encoding or a decoding.
pub(crate) fn make_missing_folder(ctx: &JobCtx, folder: &Location) -> Result<(), VfsError> {
    let vfs = ctx.registry.resolve(folder);
    let mut missing = Vec::new();
    let mut next = Some(folder.clone());
    // Whatever else a look at a folder answers, writing into it will tell.
    while let Some(folder) = next
        && vfs
            .stat_with_cancel(&folder, &ctx.cancel)
            .is_err_and(|error| error.is_not_found())
    {
        next = crate::parent_location(&folder);
        missing.push(folder);
    }
    // The topmost first: a server makes one folder at a time.
    for folder in missing.iter().rev() {
        match vfs.create_dir(folder) {
            Ok(()) => {}
            Err(error) if error.is_already_exists() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

impl SplitFile {
    #[must_use]
    pub fn new(
        source: Location,
        target_dir: Location,
        part_size: u64,
        checksum_file: bool,
    ) -> Self {
        Self {
            source,
            target_dir,
            part_size,
            checksum_file,
            make_folder: false,
            size: 0,
            report: SharedSplitReport::default(),
        }
    }

    /// Creates the target folder, with its missing parents, when the job runs.
    #[must_use]
    pub fn making_folder(mut self, make: bool) -> Self {
        self.make_folder = make;
        self
    }

    /// The report the job fills.
    #[must_use]
    pub fn report(&self) -> SharedSplitReport {
        self.report.clone()
    }

    /// The files numbered on from the `produced` parts, up to the first number
    /// that is missing. Only such a run is what an earlier split left: a file
    /// such as `name.2024` beside `name.001` is not.
    fn stale_parts(&self, ctx: &JobCtx, produced: u64) -> Vec<Location> {
        let name = self.name();
        let mut stale = Vec::new();
        for number in produced + 1..=MAX_PARTS {
            let Ok(location) = self.child(&part_name(&name, number)) else {
                break;
            };
            let entry = ctx
                .registry
                .resolve(&location)
                .stat_with_cancel(&location, &ctx.cancel);
            if !entry.is_ok_and(|entry| !entry.is_dir_like()) {
                break;
            }
            stale.push(location);
        }
        stale
    }

    fn name(&self) -> String {
        file_name(&self.source)
    }

    fn child(&self, name: &str) -> Result<Location, VfsError> {
        child_location(&self.target_dir, OsStr::new(name)).ok_or(VfsError::Unsupported)
    }

    /// Removes what was written so far (a cancelled or failed split leaves no
    /// partial parts). A part that replaced an older one is complete and
    /// stays.
    fn clean_up(ctx: &JobCtx, written: &[Location]) {
        for location in written {
            let _ = ctx.registry.resolve(location).remove(location, false);
        }
    }

    /// Writes the `parts`; `replace` says of which a file that is there may be
    /// replaced.
    #[allow(clippy::too_many_lines)]
    fn copy_parts(
        &self,
        ctx: &JobCtx,
        written: &mut Vec<Location>,
        parts: &[Location],
        replace: &dyn Fn(&Location) -> bool,
        mode: Option<u32>,
    ) -> Result<(u64, Digests, u64), VfsError> {
        let source_vfs = ctx.registry.resolve(&self.source);
        let mut input = source_vfs.open_read_with_cancel(&self.source, &ctx.cancel)?;
        let mut digests = Digests::new(self.checksum_file);
        let mut buffer = vec![0_u8; BUFFER];
        let mut total = 0_u64;
        let mut count = 0_u64;
        let planned = ctx.progress().bytes_total;
        loop {
            let index = count;
            if index >= MAX_PARTS {
                return Err(VfsError::Io {
                    location: self.source.to_string(),
                    source: std::io::Error::other(gettext("too many parts")),
                });
            }
            // A part is created only when there is data for it (the first one
            // always, so an empty file splits into one empty part).
            let first = {
                let limit = buffer
                    .len()
                    .min(usize::try_from(self.part_size).unwrap_or(usize::MAX));
                fill(&mut input, &mut buffer[..limit])
                    .map_err(|error| io_error(&self.source, error))?
            };
            if first == 0 && index > 0 {
                break;
            }
            let part = match parts.get(usize::try_from(index).unwrap_or(usize::MAX)) {
                Some(part) => part.clone(),
                // The file grew while it was split.
                None => self.child(&part_name(&self.name(), index + 1))?,
            };
            let aside = Staged::for_target(ctx, &part, replace(&part), mode)?;
            let mut output = aside.open(ctx)?;
            // A cancelled upload fails; that is no error of the target.
            let failed = |ctx: &JobCtx, error| {
                if ctx.is_cancelled() {
                    VfsError::Cancelled
                } else {
                    io_error(&part, error)
                }
            };
            written.push(aside.written.clone());
            let mut in_part = 0_u64;
            let mut chunk = first;
            loop {
                if chunk > 0 {
                    digests.update(&buffer[..chunk]);
                    fault::hit(Point::Write, path_of(&aside.written))
                        .and_then(|()| output.write_all(&buffer[..chunk]))
                        .map_err(|error| failed(ctx, error))?;
                    in_part += chunk as u64;
                    total += chunk as u64;
                    let mut progress = ctx.progress();
                    progress.bytes_done = total;
                    progress.bytes_total = planned.max(total);
                    progress.current = Some(part.clone());
                    progress.current_bytes_done = in_part;
                    progress.current_bytes_total = self.part_size.min(planned.max(total));
                    progress.files_done = index;
                    ctx.set_progress(progress);
                }
                if ctx.is_cancelled() {
                    return Err(VfsError::Cancelled);
                }
                ctx.wait_if_paused();
                if in_part >= self.part_size {
                    break;
                }
                let want = usize::try_from(self.part_size - in_part)
                    .unwrap_or(usize::MAX)
                    .min(buffer.len());
                chunk = fault::hit(Point::Read, path_of(&aside.written))
                    .and_then(|()| fill(&mut input, &mut buffer[..want]))
                    .map_err(|error| io_error(&self.source, error))?;
                if chunk == 0 {
                    break;
                }
            }
            output.flush().map_err(|error| failed(ctx, error))?;
            drop(output);
            aside.keep_mode(ctx, false);
            aside.commit(ctx)?;
            written.pop();
            // A part that replaced an older one stays, whatever follows: the
            // old one is gone.
            if !aside.replacing {
                written.push(part.clone());
            }
            count += 1;
            if in_part < self.part_size {
                break;
            }
        }
        Ok((total, digests, count))
    }
}

impl Operation for SplitFile {
    fn kind(&self) -> JobKind {
        JobKind::Split
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(
            std::slice::from_ref(&self.source),
            Some(self.target_dir.clone()),
        )
    }

    fn locations(&self) -> Option<Vec<Location>> {
        Some(vec![self.source.clone(), self.target_dir.clone()])
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        ctx.registry
            .check(FsOperation::View, std::slice::from_ref(&self.source), None)
            .map_err(VfsError::Denied)?;
        ctx.registry
            .check(FsOperation::CreateFile, &[], Some(&self.target_dir))
            .map_err(VfsError::Denied)?;
        let name = self.name();
        if !is_plain_file_name(&name) {
            return Err(VfsError::Unsupported);
        }
        let entry = ctx
            .registry
            .resolve(&self.source)
            .stat_with_cancel(&self.source, &ctx.cancel)?;
        if entry.is_dir() {
            return Err(VfsError::Io {
                location: self.source.to_string(),
                source: std::io::Error::other(gettext("a folder cannot be split")),
            });
        }
        self.size = entry.size.unwrap_or(0);
        let Some(count) = part_count(self.size, self.part_size) else {
            return Err(VfsError::Io {
                location: self.source.to_string(),
                source: std::io::Error::other(gettext(
                    "the part size is zero or would make too many parts",
                )),
            });
        };
        Ok(Plan {
            files: count,
            bytes: self.size,
        })
    }

    #[allow(clippy::too_many_lines)]
    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        if self.make_folder
            && let Err(error) = make_missing_folder(ctx, &self.target_dir)
        {
            return Outcome::Failed(FailureText::of(&error));
        }
        let name = self.name();
        let count = part_count(self.size, self.part_size).unwrap_or(1);
        let mut parts = Vec::new();
        for number in 1..=count {
            match self.child(&part_name(&name, number)) {
                Ok(location) => parts.push(location),
                Err(error) => return Outcome::Failed(FailureText::of(&error)),
            }
        }
        let crc_target = match self.child(&format!("{name}.{CRC_EXTENSION}")) {
            Ok(location) => location,
            Err(error) => return Outcome::Failed(FailureText::of(&error)),
        };
        let sha_target = if self.checksum_file {
            match self.child(&format!("{name}.{SHA256_EXTENSION}")) {
                Ok(location) => Some(location),
                Err(error) => return Outcome::Failed(FailureText::of(&error)),
            }
        } else {
            None
        };

        // Names that exist: a part that cannot be written ends the split before
        // anything is written; an existing size or checksum file may be skipped.
        let mut conflicts = Conflicts { apply_all: None };
        let mut skipped = Vec::new();
        // The files the user agreed to replace.
        let mut agreed = HashSet::new();
        let (mut write_crc, mut write_sha) = (Some(crc_target), sha_target);
        let source = ctx.registry.resolve(&self.source).stat(&self.source).ok();
        let modified = source.as_ref().and_then(|entry| entry.modified);
        let mode = source
            .as_ref()
            .and_then(|entry| source_mode(&self.source, entry));
        let shown =
            source.map(|entry| crate::ops::metadata_text(entry.size, entry.modified, false));
        for (index, part) in parts.iter().enumerate() {
            if ctx.is_cancelled() {
                return Outcome::Cancelled;
            }
            if exists(&*ctx.registry.resolve(part), part, &ctx.cancel) {
                let new = Compared {
                    is_dir: false,
                    size: Some(part_len(self.size, self.part_size, index as u64)),
                    modified,
                };
                match conflicts.resolve_new(ctx, &self.source, part, false, &new, shown.clone()) {
                    Resolution::Write(part) => {
                        agreed.insert(part);
                    }
                    Resolution::Skip => {
                        return Outcome::Partial {
                            errors: Vec::new(),
                            skipped: vec![part.clone()],
                            links: crate::jobs::LeftOutLinks::default(),
                        };
                    }
                    Resolution::Abort => return Outcome::Cancelled,
                }
            }
        }
        for slot in [&mut write_crc, &mut write_sha] {
            let Some(location) = slot.clone() else {
                continue;
            };
            if exists(&*ctx.registry.resolve(&location), &location, &ctx.cancel) {
                match conflicts.resolve(ctx, &self.source, &location, true) {
                    Resolution::Write(target) => {
                        if target == location {
                            agreed.insert(location);
                        }
                        *slot = Some(target);
                    }
                    Resolution::Skip => {
                        skipped.push(location);
                        *slot = None;
                    }
                    Resolution::Abort => return Outcome::Cancelled,
                }
            }
        }

        let all = conflicts.overwrites(ctx);
        let replace = |location: &Location| all || agreed.contains(location);
        let mut written: Vec<Location> = Vec::new();
        let (total, digests, produced) =
            match self.copy_parts(ctx, &mut written, &parts, &replace, mode) {
                Ok(result) => result,
                Err(VfsError::Cancelled) => {
                    Self::clean_up(ctx, &written);
                    return Outcome::Cancelled;
                }
                Err(error) => {
                    Self::clean_up(ctx, &written);
                    return Outcome::Failed(FailureText::of(&error));
                }
            };
        if ctx.is_cancelled() {
            Self::clean_up(ctx, &written);
            return Outcome::Cancelled;
        }
        let crc = digests.crc.finalize();
        let mut errors = Vec::new();
        if let Some(location) = write_crc {
            let text = crc_file_text(&name, total, crc);
            if let Err(error) = write_text(ctx, &location, &text, replace(&location), mode) {
                errors.push(JobError {
                    location,
                    message: FailureText::of(&error),
                });
            }
        }
        if let (Some(location), Some(hasher)) = (write_sha, digests.sha256) {
            let text = checksum::format_line(&hasher.finalize_hex(), &name);
            if let Err(error) = write_text(ctx, &location, &text, replace(&location), mode) {
                errors.push(JobError {
                    location,
                    message: FailureText::of(&error),
                });
            }
        }
        let stale = self.stale_parts(ctx, produced);
        self.report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stale = stale;
        ctx.set_progress(JobProgress {
            files_done: produced,
            files_total: produced,
            bytes_done: total,
            bytes_total: total,
            ..JobProgress::default()
        });
        Outcome::from_results(errors, skipped)
    }
}

// ----------------------------------------------------------------------------
// Joining

/// The result of one comparison of the joined file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Check {
    /// There was nothing to compare with.
    #[default]
    NotChecked,
    Passed,
    Mismatch {
        expected: String,
        actual: String,
    },
    /// The comparison file could not be used.
    Unusable(String),
}

/// What joining found out about the joined file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JoinReport {
    /// The joined file (where it was written).
    pub target: Option<Location>,
    /// The existing file that was to be replaced and was left as it was,
    /// because the joined file differs from the original.
    pub kept: Option<Location>,
    pub bytes: u64,
    pub size: Check,
    pub crc32: Check,
    pub sha256: Check,
}

impl JoinReport {
    fn checks(&self) -> [&Check; 3] {
        [&self.size, &self.crc32, &self.sha256]
    }

    /// Whether some comparison failed: the joined file is not the original.
    #[must_use]
    pub fn has_mismatch(&self) -> bool {
        self.checks()
            .iter()
            .any(|check| matches!(check, Check::Mismatch { .. }))
    }

    /// Whether at least one comparison passed and none failed or was unusable.
    #[must_use]
    pub fn is_verified(&self) -> bool {
        self.checks().iter().any(|check| **check == Check::Passed)
            && self
                .checks()
                .iter()
                .all(|check| matches!(check, Check::Passed | Check::NotChecked))
    }

    /// The names of the comparisons that passed, for the success message:
    /// "size", "CRC-32", "SHA-256".
    #[must_use]
    pub fn passed(&self) -> Vec<&'static str> {
        [
            ("size", &self.size),
            ("CRC-32", &self.crc32),
            ("SHA-256", &self.sha256),
        ]
        .into_iter()
        .filter(|(_, check)| **check == Check::Passed)
        .map(|(label, _)| label)
        .collect()
    }

    /// A sentence for each failed or unusable comparison.
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        for (label, check) in [
            (gettext("Size"), &self.size),
            (gettext("CRC-32"), &self.crc32),
            (gettext("SHA-256"), &self.sha256),
        ] {
            match check {
                Check::Mismatch { expected, actual } => {
                    // Translators: {what} is "Size", "CRC-32" or "SHA-256"; {expected} and {actual} are values.
                    problems.push(
                        gettext("{what} differs: expected {expected}, got {actual}").fill(&[
                            ("what", &label),
                            ("expected", expected),
                            ("actual", actual),
                        ]),
                    );
                }
                Check::Unusable(reason) => {
                    // Translators: {what} is "CRC-32" or "SHA-256", {reason} why it could not be checked.
                    problems.push(
                        gettext("{what} could not be checked: {reason}")
                            .fill(&[("what", &label), ("reason", reason)]),
                    );
                }
                Check::NotChecked | Check::Passed => {}
            }
        }
        problems
    }
}

/// The report of a join, shared with the app (filled while the job runs).
pub type SharedJoinReport = Arc<Mutex<JoinReport>>;

/// Joins parts into one file (a job) and compares the result with the `.crc`
/// and `.sha256` files when given.
pub struct JoinFiles {
    /// The parts in order.
    pub parts: Vec<Location>,
    /// The file to write.
    pub target: Location,
    pub crc_file: Option<Location>,
    pub sha256_file: Option<Location>,
    /// The name of the original file, to find its line in the `.sha256` file.
    pub original_name: String,
    make_folder: bool,
    report: SharedJoinReport,
    expected: CrcInfo,
    expected_sha256: Option<Check>,
    sizes: Vec<u64>,
    /// When the newest part was modified.
    modified: Option<std::time::SystemTime>,
    /// The permission bits every part has.
    mode: Option<u32>,
}

impl JoinFiles {
    #[must_use]
    pub fn new(
        parts: Vec<Location>,
        target: Location,
        crc_file: Option<Location>,
        sha256_file: Option<Location>,
        original_name: String,
    ) -> (Self, SharedJoinReport) {
        let report = SharedJoinReport::default();
        (
            Self {
                parts,
                target,
                crc_file,
                sha256_file,
                original_name,
                make_folder: false,
                report: report.clone(),
                expected: CrcInfo::default(),
                expected_sha256: None,
                sizes: Vec::new(),
                modified: None,
                mode: None,
            },
            report,
        )
    }

    /// Creates the target folder, with its missing parents, when the job runs.
    #[must_use]
    pub fn making_folder(mut self, make: bool) -> Self {
        self.make_folder = make;
        self
    }

    fn store(&self, report: JoinReport) {
        *self
            .report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = report;
    }

    /// The SHA-256 the `.sha256` file lists for the original: `Ok(digest)`.
    fn read_sha256(&self, ctx: &JobCtx, location: &Location) -> Result<String, String> {
        let text = read_small(&*ctx.registry.resolve(location), location, &ctx.cancel)
            .map_err(|error| error.to_string())?;
        let list = checksum::parse(&text, Some(Algorithm::Sha256));
        let entry = list
            .entries
            .iter()
            .find(|entry| entry.name == self.original_name)
            .or_else(|| (list.entries.len() == 1).then(|| &list.entries[0]))
            .ok_or_else(|| gettext("it does not list the file"))?;
        if entry.algorithm != Algorithm::Sha256 {
            return Err(gettext("it is not a SHA-256 file"));
        }
        Ok(entry.digest.clone())
    }
}

impl Operation for JoinFiles {
    fn kind(&self) -> JobKind {
        JobKind::Join
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(&self.parts, Some(self.target.clone()))
    }

    fn locations(&self) -> Option<Vec<Location>> {
        let mut locations = self.parts.clone();
        locations.push(self.target.clone());
        Some(locations)
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        ctx.registry
            .check(FsOperation::View, &self.parts, None)
            .map_err(VfsError::Denied)?;
        let parent = crate::parent_location(&self.target).ok_or(VfsError::Unsupported)?;
        ctx.registry
            .check(FsOperation::CreateFile, &[], Some(&parent))
            .map_err(VfsError::Denied)?;
        self.sizes.clear();
        self.modified = None;
        self.mode = None;
        for part in &self.parts {
            let entry = ctx
                .registry
                .resolve(part)
                .stat_with_cancel(part, &ctx.cancel)?;
            if entry.is_dir() {
                return Err(VfsError::Io {
                    location: part.to_string(),
                    source: std::io::Error::other(gettext("a part is a folder")),
                });
            }
            self.sizes.push(entry.size.unwrap_or(0));
            self.mode = narrower(self.mode, source_mode(part, &entry));
            self.modified = self.modified.max(entry.modified);
        }
        let mut report = JoinReport::default();
        self.expected = CrcInfo::default();
        if let Some(location) = self.crc_file.clone() {
            let parsed = read_small(&*ctx.registry.resolve(&location), &location, &ctx.cancel)
                .map_err(|error| error.to_string())
                .and_then(|text| parse_crc_file(&text).map_err(|error| error.describe()));
            match parsed {
                Ok(info) => self.expected = info,
                Err(reason) => {
                    report.size = Check::Unusable(reason.clone());
                    report.crc32 = Check::Unusable(reason);
                }
            }
        }
        self.expected_sha256 = None;
        if let Some(location) = self.sha256_file.clone() {
            self.expected_sha256 = Some(match self.read_sha256(ctx, &location) {
                Ok(digest) => Check::Mismatch {
                    expected: digest,
                    actual: String::new(),
                },
                Err(reason) => Check::Unusable(reason),
            });
        }
        self.store(report);
        Ok(Plan {
            files: self.parts.len() as u64,
            bytes: self.sizes.iter().sum(),
        })
    }

    #[allow(clippy::too_many_lines)]
    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        if self.make_folder
            && let Some(folder) = crate::parent_location(&self.target)
            && let Err(error) = make_missing_folder(ctx, &folder)
        {
            return Outcome::Failed(FailureText::of(&error));
        }
        let total: u64 = self.sizes.iter().sum();
        let mut target = self.target.clone();
        let target_vfs = ctx.registry.resolve(&target);
        let mut conflicts = Conflicts { apply_all: None };
        let mut replace = conflicts.overwrites(ctx);
        if exists(&*target_vfs, &target, &ctx.cancel) {
            let first = self
                .parts
                .first()
                .cloned()
                .unwrap_or_else(|| target.clone());
            // The source of the question is the joined file, not its first part.
            let new = Compared {
                is_dir: false,
                size: Some(total),
                modified: self.modified,
            };
            let shown = crate::ops::metadata_text(new.size, new.modified, false);
            match conflicts.resolve_new(ctx, &first, &target, true, &new, Some(shown)) {
                Resolution::Write(chosen) => {
                    replace = chosen == target;
                    target = chosen;
                }
                Resolution::Skip => {
                    return Outcome::Partial {
                        errors: Vec::new(),
                        skipped: vec![target],
                        links: crate::jobs::LeftOutLinks::default(),
                    };
                }
                Resolution::Abort => return Outcome::Cancelled,
            }
        }
        let vfs = ctx.registry.resolve(&target);
        let aside = match Staged::for_target(ctx, &target, replace, self.mode) {
            Ok(aside) => aside,
            Err(error) => return Outcome::Failed(FailureText::of(&error)),
        };
        let written = aside.written.clone();
        let mut output = match aside.open(ctx) {
            Ok(output) => output,
            Err(VfsError::Cancelled) => return Outcome::Cancelled,
            Err(error) => return Outcome::Failed(FailureText::of(&error)),
        };
        let mut crc = crc32fast::Hasher::new();
        let mut sha = self
            .expected_sha256
            .as_ref()
            .filter(|check| matches!(check, Check::Mismatch { .. }))
            .map(|_| Hasher::new(Algorithm::Sha256));
        let mut buffer = vec![0_u8; BUFFER];
        let mut done = 0_u64;
        let fail = |ctx: &JobCtx, outcome: Outcome| {
            aside.discard(ctx);
            outcome
        };
        for (index, part) in self.parts.iter().enumerate() {
            let mut input = match ctx
                .registry
                .resolve(part)
                .open_read_with_cancel(part, &ctx.cancel)
            {
                Ok(input) => input,
                Err(VfsError::Cancelled) => {
                    drop(output);
                    return fail(ctx, Outcome::Cancelled);
                }
                Err(error) => {
                    drop(output);
                    return fail(ctx, Outcome::Failed(FailureText::of(&error)));
                }
            };
            let size = self.sizes.get(index).copied().unwrap_or(0);
            let mut in_part = 0_u64;
            loop {
                if ctx.is_cancelled() {
                    drop(output);
                    return fail(ctx, Outcome::Cancelled);
                }
                ctx.wait_if_paused();
                let count = match fault::hit(Point::Read, path_of(&written))
                    .and_then(|()| input.read(&mut buffer))
                {
                    Ok(0) => break,
                    Ok(count) => count,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        drop(output);
                        return fail(
                            ctx,
                            Outcome::Failed(FailureText::of(&io_error(part, error))),
                        );
                    }
                };
                crc.update(&buffer[..count]);
                if let Some(hasher) = &mut sha {
                    hasher.update(&buffer[..count]);
                }
                if let Err(error) = fault::hit(Point::Write, path_of(&written))
                    .and_then(|()| output.write_all(&buffer[..count]))
                {
                    drop(output);
                    let outcome = if ctx.is_cancelled() {
                        Outcome::Cancelled
                    } else {
                        Outcome::Failed(FailureText::of(&io_error(&target, error)))
                    };
                    return fail(ctx, outcome);
                }
                in_part += count as u64;
                done += count as u64;
                ctx.set_progress(JobProgress {
                    current: Some(part.clone()),
                    current_bytes_done: in_part,
                    current_bytes_total: size,
                    files_done: index as u64,
                    files_total: self.parts.len() as u64,
                    bytes_done: done,
                    bytes_total: total.max(done),
                    ..JobProgress::default()
                });
            }
        }
        if let Err(error) = output.flush() {
            drop(output);
            let outcome = if ctx.is_cancelled() {
                Outcome::Cancelled
            } else {
                Outcome::Failed(FailureText::of(&io_error(&target, error)))
            };
            return fail(ctx, outcome);
        }
        drop(output);
        aside.keep_mode(ctx, false);

        // Compare with what the set says about the original.
        let mut report = self
            .report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        report.bytes = done;
        let actual_crc = crc.finalize();
        if let Some(expected) = self.expected.size {
            report.size = if expected == done {
                Check::Passed
            } else {
                Check::Mismatch {
                    expected: expected.to_string(),
                    actual: done.to_string(),
                }
            };
        }
        if let Some(expected) = self.expected.crc32 {
            report.crc32 = if expected == actual_crc {
                Check::Passed
            } else {
                Check::Mismatch {
                    expected: format!("{expected:08X}"),
                    actual: format!("{actual_crc:08X}"),
                }
            };
        }
        match (&self.expected_sha256, sha) {
            (Some(Check::Mismatch { expected, .. }), Some(hasher)) => {
                let actual = hasher.finalize_hex();
                report.sha256 = if actual.eq_ignore_ascii_case(expected) {
                    Check::Passed
                } else {
                    Check::Mismatch {
                        expected: expected.clone(),
                        actual,
                    }
                };
            }
            (Some(other), _) => report.sha256 = other.clone(),
            (None, _) => {}
        }
        // A result that differs from the original replaces nothing: it is
        // kept beside the existing file under a free name.
        let mut kept = None;
        if written != target {
            let named = if aside.replacing && report.has_mismatch() {
                loop {
                    let named = crate::ops::auto_rename(&target, &*vfs)
                        .and_then(|name| aside.name(ctx, &name, true).map(|()| name));
                    match named {
                        // Taken since it was picked: the next one.
                        Err(error) if error.is_already_exists() && !ctx.is_cancelled() => {}
                        named => {
                            break named.map(|name| {
                                kept = Some(std::mem::replace(&mut target, name));
                            });
                        }
                    }
                }
            } else {
                aside.commit(ctx)
            };
            if let Err(error) = named {
                let outcome = if ctx.is_cancelled() {
                    Outcome::Cancelled
                } else {
                    Outcome::Failed(FailureText::of(&error))
                };
                return fail(ctx, outcome);
            }
        }
        report.target = Some(target.clone());
        report.kept = kept;
        self.store(report.clone());
        if report.has_mismatch() {
            let problems = report.problems().join("; ");
            let message = match &report.kept {
                // Translators: {problems} lists what differs, {name} is the file that was to be replaced.
                Some(existing) => gettext(
                    "the joined file differs from the original: {problems}. {name} was not replaced",
                )
                .fill(&[
                    ("problems", &problems),
                    ("name", &file_name(existing)),
                ]),
                None => gettext("the joined file differs from the original: {problems}")
                    .fill(&[("problems", &problems)]),
            };
            return Outcome::Partial {
                errors: vec![JobError {
                    location: target,
                    message: message.into(),
                }],
                skipped: Vec::new(),
                links: crate::jobs::LeftOutLinks::default(),
            };
        }
        Outcome::Ok
    }
}

#[cfg(test)]
mod tests;
