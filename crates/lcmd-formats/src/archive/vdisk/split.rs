//! Split raw images: a raw disk cut into parts `name.001`, `name.002`, …
//! (`split -d -a 3 --numeric-suffixes=1`, Total Commander's "Split file",
//! forensic tools' segmented raw images), or `name.000`, `name.001`, … The
//! first part is opened as a raw disk ([`super::container`]); its disk is
//! every part, one after the other ([`SplitMap`]).
//!
//! Rules for the parts ([`open`]):
//!
//! - Names: the first part's name ends with a dot and three to nine digits
//!   ([`parse`]); later parts have the same stem and the following numbers,
//!   printed with at least as many digits (`name.999` is followed by
//!   `name.1000`). The first part is `name.000` when that file exists, else
//!   `name.001`. Parts are found by name in the first part's folder only
//!   (at most [`MAX_FOLDER_SCAN`] names are looked at), never through the
//!   archive layer: a split image inside an archive is its first part alone.
//! - The numbers must follow each other: a gap is refused naming the first
//!   missing part ([`SplitProblem::Missing`]). Without later parts the file
//!   is an ordinary raw image.
//! - Every part but the last has the first part's size; the last is not
//!   empty and not larger ([`SplitProblem::Size`], naming the part).
//! - At most [`MAX_PARTS`] parts ([`SplitProblem::TooMany`]).
//! - Every later part is a regular file: not a symbolic link (not even to a
//!   regular file: writes would land in the file it points to), folder,
//!   FIFO, socket or device, and not the same file as another part (a hard
//!   link): [`SplitProblem::NotFile`]. Its type is read without following
//!   links before it is opened, it is opened without blocking and without
//!   following a link (`O_NONBLOCK | O_NOFOLLOW` on Linux), and the opened
//!   file must still be the regular file of the same identity and size
//!   ([`SplitParts`], every time a reader or writer opens it).
//! - A later part opened by itself (`name.002`, or `name.001` next to a
//!   `name.000`) is refused naming the first part when that exists
//!   ([`SplitProblem::NotFirst`]): writing it alone would change the joined
//!   disk behind its partition table. A later part without its first part
//!   (copied alone) is an ordinary raw image if its content is one.
//!
//! Writing goes in place into the part that holds each range: a write that
//! crosses into the next part is split there, the parts never grow (writes
//! past the size a part had when the image was opened fail), and no part is
//! added. Every part is checked to open for writing before anything is
//! written ([`SplitParts::check_writable`]).
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::i18n::{Fill, gettext, ngettext};
use crate::n_;
use crate::vfs::ReadSeek;

use super::DiskError;
use super::container::{MAX_FOLDER_SCAN, Siblings};
use super::device::{Disk, ImageFile, ImageFiles, SplitMap, WriteSupport, open_split};
use super::diagnosis::{Category, Item, Refusal, SplitProblem};
use crate::file_id::FileId;

/// Most parts of a split image (`name.000` to `name.999`).
pub const MAX_PARTS: u32 = 1000;
/// Fewest digits of a part number.
const MIN_DIGITS: usize = 3;
/// Most digits of a part number looked at.
const MAX_DIGITS: usize = 9;

/// The name of a part: its stem, the number of digits and the number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartName<'a> {
    pub stem: &'a str,
    pub width: usize,
    pub number: u64,
}

impl PartName<'_> {
    /// The name of part `number` of the same image.
    pub fn with_number(&self, number: u64) -> String {
        part_name(self.stem, self.width, number)
    }
}

fn part_name(stem: &str, width: usize, number: u64) -> String {
    format!("{stem}.{number:0width$}")
}

/// `name` as the name of a part of a split image: a non-empty stem, a dot
/// and three to nine digits (`disk.img.001`).
pub fn parse(name: &str) -> Option<PartName<'_>> {
    let (stem, digits) = name.rsplit_once('.')?;
    if stem.is_empty()
        || !(MIN_DIGITS..=MAX_DIGITS).contains(&digits.len())
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some(PartName {
        stem,
        width: digits.len(),
        number: digits.parse().ok()?,
    })
}

/// Whether a file named `name` may be a part of a split raw image (and is
/// read to check its content, as files with a disk image suffix are).
pub fn is_part_name(name: &str) -> bool {
    parse(name).is_some()
}

/// The size of the disk a local file `path` of `len` bytes would have when
/// it is the first part of a split image: its size and that of the parts
/// that follow it by name (looked up one by one, stopping at the first
/// missing one; no other check), else `len`. For probes, which check that
/// partitions start inside the disk.
pub fn probe_len(path: &Path, len: u64) -> u64 {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return len;
    };
    let Some(part) = parse(name) else {
        return len;
    };
    let dir = path.parent().unwrap_or(Path::new(""));
    if part.number != 0 && part.number != 1 {
        return len;
    }
    let mut total = len;
    for number in part.number + 1..part.number + u64::from(MAX_PARTS) {
        match fs::symlink_metadata(dir.join(part.with_number(number))) {
            Ok(metadata) if metadata.is_file() => {
                total = total.saturating_add(metadata.len());
            }
            _ => break,
        }
    }
    total
}

/// One later part, as found when the image was opened.
#[derive(Clone, Debug)]
struct Part {
    name: String,
    len: u64,
    id: FileId,
}

/// The later parts of a split image: image file `n` is part `n` after the
/// first. Each is opened by name in the first part's folder, checked to be
/// the regular file found when the image was opened (identity and size),
/// and written only within that size.
#[derive(Clone, Debug)]
pub struct SplitParts {
    dir: PathBuf,
    parts: Arc<[Part]>,
}

/// Why a part cannot be used after the image was opened (it changed).
fn changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        gettext("a part of the split disk image changed after it was opened"),
    )
}

/// Opens `path` without blocking on special files and without following a
/// symbolic link (Linux; elsewhere the identity check after opening catches
/// a link).
fn open_part(path: &Path, write: bool) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(write);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::NOFOLLOW;
        options.custom_flags(flags.bits().cast_signed());
    }
    options.open(path)
}

/// Opens the file at `path` that was the regular file `id` when the image was
/// opened (also for VMDK extent files): not a symbolic link now, opened
/// without blocking and without following a link ([`open_part`]), and still
/// a regular file of that identity once open. Fails with `changed` otherwise.
pub(crate) fn open_regular(
    path: &Path,
    id: &FileId,
    write: bool,
    changed: fn() -> io::Error,
) -> io::Result<File> {
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(changed());
    }
    let file = open_part(path, write)?;
    let opened = file.metadata()?;
    // The identity of the file opened (device and inode, or volume and file
    // index), not of whatever the path names now.
    if !opened.is_file() || FileId::of_file(&file)? != *id {
        return Err(changed());
    }
    Ok(file)
}

impl SplitParts {
    fn part(&self, file: u32) -> io::Result<&Part> {
        usize::try_from(file)
            .ok()
            .and_then(|file| file.checked_sub(1))
            .and_then(|index| self.parts.get(index))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad disk image file number"))
    }

    /// Opens `part`, checked: a regular file (not a link), the one found
    /// when the image was opened, of the same size.
    fn open_checked(&self, part: &Part, write: bool) -> io::Result<File> {
        let file = open_regular(&self.dir.join(&part.name), &part.id, write, changed)?;
        if file.metadata()?.len() != part.len {
            return Err(changed());
        }
        Ok(file)
    }
}

impl ImageFiles for SplitParts {
    fn open(&self, file: u32) -> io::Result<Box<dyn ReadSeek + Send>> {
        let part = self.part(file)?;
        Ok(Box::new(self.open_checked(part, false)?))
    }

    fn open_writable(&self, file: u32) -> io::Result<Box<dyn ImageFile>> {
        let part = self.part(file)?;
        Ok(Box::new(Bounded::new(
            self.open_checked(part, true)?,
            part.len,
        )))
    }

    fn check_writable(&self) -> io::Result<()> {
        for part in self.parts.iter() {
            drop(self.open_checked(part, true)?);
        }
        Ok(())
    }
}

/// A part (or a flat VMDK extent file) opened for writing: writes past its
/// size fail before anything is written, so it never grows.
#[derive(Debug)]
pub(super) struct Bounded {
    file: File,
    len: u64,
}

impl Bounded {
    /// `file`, written only below `len`.
    pub(super) fn new(file: File, len: u64) -> Self {
        Self { file, len }
    }
}

impl Read for Bounded {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.file.read(buffer)
    }
}

impl Seek for Bounded {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.file.seek(from)
    }
}

impl Write for Bounded {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let at = self.file.stream_position()?;
        if at
            .checked_add(buffer.len() as u64)
            .is_none_or(|end| end > self.len)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                gettext("write past the end of a part of the split disk image"),
            ));
        }
        self.file.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl ImageFile for Bounded {
    fn sync(&mut self) -> io::Result<()> {
        self.file.sync_data()
    }
}

fn refusal(problem: SplitProblem, message: String, items: Vec<Item>) -> DiskError {
    Refusal {
        category: Category::SplitImage(problem),
        message,
        items,
        facts: Vec::new(),
    }
    .into()
}

fn missing(name: &str, next: &str) -> DiskError {
    refusal(
        SplitProblem::Missing,
        // Translators: {part} is a file name such as disk.img.002.
        gettext("Part {part} of this split disk image is missing").fill(&[("part", &name)]),
        vec![
            Item::new("missing part", name),
            Item::new("next part found", next),
        ],
    )
}

fn not_file(name: &str, kind: &str) -> DiskError {
    refusal(
        SplitProblem::NotFile,
        // Translators: {part} is a file name such as disk.img.002.
        gettext("Part {part} of this split disk image is not a regular file")
            .fill(&[("part", &name)]),
        vec![Item::new("part", name), Item::new("kind", kind)],
    )
}

fn wrong_size(name: &str, len: u64, expected: u64, last: bool) -> DiskError {
    let message = if last {
        // Translators: {part} is a file name such as disk.img.004.
        gettext(
            "The last part {part} of this split disk image is empty or larger than the first part",
        )
    } else {
        // Translators: {part} is a file name such as disk.img.002.
        gettext("Part {part} of this split disk image does not have the size of the first part")
    };
    refusal(
        SplitProblem::Size,
        message.fill(&[("part", &name)]),
        vec![
            Item::new("part", name),
            Item::new("size", format!("{len} bytes")),
            Item::new(
                if last {
                    "largest size"
                } else {
                    "expected size"
                },
                format!("{expected} bytes"),
            ),
        ],
    )
}

fn too_many(first: &str) -> DiskError {
    refusal(
        SplitProblem::TooMany,
        ngettext(
            "This split disk image has more than {count} part",
            "This split disk image has more than {count} parts",
            u64::from(MAX_PARTS),
        )
        .fill(&[("count", &MAX_PARTS)]),
        vec![
            Item::new("first part", first),
            Item::new("most parts", MAX_PARTS.to_string()),
        ],
    )
}

fn not_first(name: &str, first: &str) -> DiskError {
    refusal(
        SplitProblem::NotFirst,
        // Translators: {part} and {first} are file names such as disk.img.002
        // and disk.img.001.
        gettext(
            "{part} is a later part of a split disk image; open its first part {first} instead",
        )
        .fill(&[("part", &name), ("first", &first)]),
        vec![Item::new("part", name), Item::new("first part", first)],
    )
}

/// Whether anything (even a broken link) has the name `name` in `dir`.
fn exists(dir: &Path, name: &str) -> bool {
    fs::symlink_metadata(dir.join(name)).is_ok()
}

/// The numbers of the parts after `first` of the split image `part` in
/// `dir` (unsorted): names with the same stem and a number printed with
/// `part.width` digits or more.
fn later_numbers(dir: &Path, part: &PartName<'_>, first: u64) -> Result<Vec<u64>, DiskError> {
    let first_name = part.with_number(first);
    let mut numbers = Vec::new();
    for entry in fs::read_dir(dir)?.take(MAX_FOLDER_SCAN) {
        let Ok(entry) = entry else { continue };
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(found) = name.rsplit_once('.').and_then(|(stem, digits)| {
            (stem == part.stem
                && digits.len() >= part.width
                && digits.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| digits.parse::<u64>().ok())
            .flatten()
        }) else {
            continue;
        };
        if found <= first || part.with_number(found) != name {
            continue;
        }
        if numbers.len() + 1 >= MAX_PARTS as usize {
            return Err(too_many(&first_name));
        }
        numbers.push(found);
    }
    Ok(numbers)
}

/// The disk of the split image whose first part is the local image of
/// `siblings` (`first_len` bytes long), or `None` when the image is not
/// named like a part or has no later parts (an ordinary raw image). Refused
/// as the [module documentation](self) says.
pub(super) fn open(siblings: &Siblings, first_len: u64) -> Result<Option<Disk>, DiskError> {
    let Some(name) = siblings.image_name() else {
        return Ok(None);
    };
    let Some(part) = parse(name) else {
        return Ok(None);
    };
    let dir = siblings.dir();
    // `name.000` when there is one.
    let first = u64::from(part.number != 0 && !exists(dir, &part.with_number(0)));
    if part.number != first {
        let first_name = part.with_number(first);
        if part.number > first && exists(dir, &first_name) {
            return Err(not_first(name, &first_name));
        }
        // A later part alone.
        return Ok(None);
    }
    let mut numbers = later_numbers(dir, &part, first)?;
    if numbers.is_empty() || first_len == 0 {
        return Ok(None);
    }
    numbers.sort_unstable();
    for (index, &number) in numbers.iter().enumerate() {
        let expected = first + 1 + index as u64;
        if number != expected {
            return Err(missing(
                &part.with_number(expected),
                &part.with_number(number),
            ));
        }
    }
    // The parts seen, by identity: a part that is another one (a hard link).
    let mut names = HashMap::new();
    names.insert(FileId::of_path(&dir.join(name))?, name.to_owned());
    let mut parts = Vec::with_capacity(numbers.len());
    let mut total = first_len;
    for (index, &number) in numbers.iter().enumerate() {
        let part_name = part.with_number(number);
        let path = dir.join(&part_name);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let next = numbers
                    .get(index + 1)
                    .map_or_else(String::new, |next| part.with_number(*next));
                return Err(missing(&part_name, &next));
            }
            Err(error) => return Err(error.into()),
        };
        let kind = metadata.file_type();
        if kind.is_symlink() {
            return Err(not_file(&part_name, "symbolic link"));
        }
        if kind.is_dir() {
            return Err(not_file(&part_name, "folder"));
        }
        if !kind.is_file() {
            return Err(not_file(&part_name, "special file"));
        }
        let id = FileId::of(&path, &metadata)?;
        if let Some(other) = names.get(&id) {
            return Err(not_file(&part_name, &format!("the same file as {other}")));
        }
        let len = metadata.len();
        let last = index + 1 == numbers.len();
        if (last && (len == 0 || len > first_len)) || (!last && len != first_len) {
            return Err(wrong_size(&part_name, len, first_len, last));
        }
        total = total
            .checked_add(len)
            .ok_or(super::invalid(n_!("the disk image is too large")))?;
        names.insert(id, part_name.clone());
        parts.push(Part {
            name: part_name,
            len,
            id,
        });
    }
    let files = SplitParts {
        dir: dir.to_path_buf(),
        parts: parts.into(),
    };
    Ok(Some(
        Disk::new(
            total,
            Arc::new(SplitMap {
                part_bytes: first_len,
            }),
        )
        .with_files(Arc::new(files))
        .writable(WriteSupport::Writable(open_split)),
    ))
}

#[cfg(test)]
#[path = "split_tests.rs"]
mod tests;
