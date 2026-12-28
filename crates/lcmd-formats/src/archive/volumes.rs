//! Multipart archives: one archive stored in several files (volumes) in one
//! folder.
//!
//! Sets ([`VolumeKind`]), each opened through its *main volume* (the file
//! the tools are given and that the panel shows):
//!
//! - 7z volumes `name.7z.001`, `name.7z.002`, … (main: `.001`), read by
//!   7-Zip, which joins them itself.
//! - RAR volumes `name.part1.rar`, `name.part2.rar`, … (any number of
//!   digits; main: part 1) and the older naming `name.rar`, `name.r00`,
//!   `name.r01`, … `name.r99`, `name.s00`, … (main: `.rar`), read by 7-Zip or
//!   unrar, which find the other volumes themselves. A self-extracting set
//!   has a program as its first volume instead (`name.part1.exe` or
//!   `name.exe`, as `WinRAR` writes them): it is the main volume when no
//!   `.rar` main volume exists ([`sfx_main`]); Enter still runs it, as any
//!   program, while its later volumes open the set through it.
//! - Spanned ZIP archives `name.z01`, `name.z02`, …, `name.zip` (`zip -s`,
//!   `WinZip`; main: `.zip`, which holds the central directory), read by
//!   7-Zip.
//! - Split files `name.<ext>.001`, `name.<ext>.002`, … of an archive that
//!   lcmd reads itself (ZIP, TAR, compressed TAR, single compressed files;
//!   [`joinable`]): Total Commander's Split file, `split`. lcmd reads the
//!   parts one after the other as one file ([`JoinedReader`]), without a
//!   temporary copy, and opens it by its name without the number.
//!   Split disk and disc images are not sets here: the disk image layer
//!   joins them ([`super::vdisk::split`]).
//!
//! Rules ([`open`]): the volumes are the files of the main volume's folder
//! whose names follow its pattern (at most [`MAX_FOLDER_SCAN`] names are
//! looked at); their numbers must follow each other from the first, so a
//! gap is refused naming the first missing volume ([`VolumeError::Missing`]);
//! a set has at most [`MAX_VOLUMES`] volumes; every volume after the main
//! one is a regular file, not a symbolic link, folder or special file. A
//! volume that is not the main one is refused naming the main volume
//! ([`VolumeError::NotMain`]): callers that open a set from any of its
//! volumes ask [`main_volume`] first. A missing last volume cannot be told
//! from the names; the tools (or the archive's own structure) report it.
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use crate::archive::vdisk::container::MAX_FOLDER_SCAN;
use crate::file_id::FileId;
use crate::i18n::{Fill, gettext, ngettext};

/// The most volumes of one set.
pub const MAX_VOLUMES: u64 = 1000;
/// Fewest digits of the number of a split file part (`.001`).
const MIN_SPLIT_DIGITS: usize = 3;
/// Most digits of a volume number looked at.
const MAX_DIGITS: usize = 9;

/// How the volumes of a set are named and read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeKind {
    /// `name.7z.001`, `name.7z.002`, …: 7-Zip joins them itself.
    SevenZip,
    /// `name.part1.rar`, `name.part2.rar`, … (RAR 3 and later).
    RarParts,
    /// `name.rar`, `name.r00`, `name.r01`, … (the older RAR naming).
    RarOld,
    /// `name.z01`, …, `name.zip` (`zip -s`): 7-Zip reads them.
    ZipSpanned,
    /// `name.<ext>.001`, … of a format lcmd reads itself: joined by lcmd.
    Joined,
}

/// Why the volumes of a set cannot be used.
#[derive(Debug)]
pub enum VolumeError {
    /// The volume `name` is missing (`name` is the first missing one).
    Missing { name: String },
    /// `name` is a later volume of the set whose main volume is `main`.
    NotMain { name: String, main: String },
    /// The volume `name` is not a regular file.
    NotFile { name: String },
    /// The set has more than [`MAX_VOLUMES`] volumes.
    TooMany,
    /// Reading the folder or a volume failed.
    Io(io::Error),
}

impl std::fmt::Display for VolumeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            // Translators: {volume} is a file name such as backup.7z.003.
            Self::Missing { name } => gettext("Volume {volume} of this multipart archive is missing")
                .fill(&[("volume", name)]),
            Self::NotMain { name, main } => gettext(
                // Translators: {volume} and {first} are file names such as
                // backup.part3.rar and backup.part1.rar.
                "{volume} is a later volume of a multipart archive; open its first volume {first} instead",
            )
            .fill(&[("volume", name), ("first", main)]),
            Self::NotFile { name } => {
                // Translators: {volume} is a file name such as backup.7z.002.
                gettext("Volume {volume} of this multipart archive is not a regular file")
                    .fill(&[("volume", name)])
            }
            Self::TooMany => ngettext(
                "This multipart archive has more than {count} volume",
                "This multipart archive has more than {count} volumes",
                MAX_VOLUMES,
            )
            .fill(&[("count", &MAX_VOLUMES)]),
            Self::Io(error) => error.to_string(),
        };
        formatter.write_str(&message)
    }
}

impl std::error::Error for VolumeError {}

impl From<io::Error> for VolumeError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The names of the volumes of one set: which one is at each position.
/// Position 0 is the first volume in reading order.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Pattern {
    kind: VolumeKind,
    /// Text before the number (`backup.7z.`, `backup.part`, `backup.`).
    prefix: String,
    /// Text after the number (`.rar`; empty for the others).
    suffix: String,
    /// Digits of the number in the name the pattern came from.
    width: usize,
    /// The extension letters as written (`rar`/`RAR`, `zip`/`ZIP`): later
    /// volumes of the older RAR and of spanned ZIP use the same case.
    upper: bool,
}

/// `name` split at its last dot: the part before it and the extension.
fn extension(name: &str) -> Option<(&str, &str)> {
    name.rsplit_once('.')
        .filter(|(stem, extension)| !stem.is_empty() && !extension.is_empty())
}

fn all_digits(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_DIGITS && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// Whether the file name `name` (a split part's name without its number)
/// is that of a format lcmd reads itself, so its parts are joined: ZIP,
/// TAR, compressed TAR and single compressed files.
pub fn joinable(name: &str) -> bool {
    const KINDS: &[&str] = &[
        "archive/zip",
        "archive/tar",
        "archive/tar.gz",
        "archive/tar.bz2",
        "archive/tar.xz",
        "archive/tar.zst",
        "archive/gz",
        "archive/bz2",
        "archive/xz",
        "archive/zst",
    ];
    super::builtin_formats()
        .iter()
        .find(|format| format.matches_name(name))
        .is_some_and(|format| KINDS.contains(&format.kind().as_str()))
}

impl Pattern {
    /// The pattern of the set `name` would belong to, and its position.
    fn parse(name: &str) -> Option<(Self, u64)> {
        let (stem, last) = extension(name)?;
        let lower = last.to_ascii_lowercase();
        let upper = last.bytes().any(|byte| byte.is_ascii_uppercase());
        // `name.<ext>.NNN`: 7z volumes or a split file.
        if all_digits(last) && last.len() >= MIN_SPLIT_DIGITS {
            let number: u64 = last.parse().ok()?;
            let (_, inner) = extension(stem)?;
            let kind = if inner.eq_ignore_ascii_case("7z") {
                VolumeKind::SevenZip
            } else if joinable(stem) {
                VolumeKind::Joined
            } else {
                return None;
            };
            return Some((
                Self {
                    kind,
                    prefix: format!("{stem}."),
                    suffix: String::new(),
                    width: last.len(),
                    upper,
                },
                number.checked_sub(1)?,
            ));
        }
        if lower == "rar" {
            // `name.partN.rar`
            if let Some((base, part)) = extension(stem)
                && part.len() > 4
                && part[..4].eq_ignore_ascii_case("part")
                && all_digits(&part[4..])
            {
                let number: u64 = part[4..].parse().ok()?;
                return Some((
                    Self {
                        kind: VolumeKind::RarParts,
                        prefix: format!("{base}.{}", &part[..4]),
                        suffix: format!(".{last}"),
                        width: part.len() - 4,
                        upper,
                    },
                    number.checked_sub(1)?,
                ));
            }
            return Some((Self::old_rar(stem, upper), 0));
        }
        if lower == "zip" {
            return Some((Self::spanned_zip(stem, upper), u64::MAX));
        }
        let mut letters = lower.bytes();
        let (Some(letter), Some(first_digit)) = (letters.next(), letters.next()) else {
            return None;
        };
        let digits = &last[1..];
        if !first_digit.is_ascii_digit() || !all_digits(digits) {
            return None;
        }
        let number: u64 = digits.parse().ok()?;
        match letter {
            // `name.r00` … `name.z99` after `name.rar`.
            b'r'..=b'y' if digits.len() == 2 => {
                let series = u64::from(letter - b'r');
                Some((Self::old_rar(stem, upper), 1 + series * 100 + number))
            }
            // `name.z01`, … before `name.zip`.
            b'z' if number >= 1 && digits.len() >= 2 => {
                Some((Self::spanned_zip(stem, upper), number - 1))
            }
            _ => None,
        }
    }

    /// The pattern of the RAR set whose self-extracting first volume is
    /// named `name` (`name.part1.exe`, `name.part01.exe`, `name.exe`), by
    /// name only. Later volumes are `.rar` (`.r00`, …) files.
    fn parse_sfx(name: &str) -> Option<Self> {
        let (stem, last) = extension(name)?;
        if !last.eq_ignore_ascii_case("exe") {
            return None;
        }
        let upper = last.bytes().any(|byte| byte.is_ascii_uppercase());
        if let Some((base, part)) = extension(stem)
            && part.len() > 4
            && part[..4].eq_ignore_ascii_case("part")
            && all_digits(&part[4..])
        {
            let number: u64 = part[4..].parse().ok()?;
            return (number == 1).then(|| Self {
                kind: VolumeKind::RarParts,
                prefix: format!("{base}.{}", &part[..4]),
                suffix: if upper { ".RAR" } else { ".rar" }.to_owned(),
                width: part.len() - 4,
                upper,
            });
        }
        Some(Self::old_rar(stem, upper))
    }

    /// The names a self-extracting first volume of this set may have
    /// (`.exe` in either case), for RAR sets only.
    fn sfx_main_names(&self) -> Vec<String> {
        let stem = match self.kind {
            VolumeKind::RarParts => format!("{}{:0width$}", self.prefix, 1, width = self.width),
            VolumeKind::RarOld => self.prefix.trim_end_matches('.').to_owned(),
            _ => return Vec::new(),
        };
        vec![format!("{stem}.exe"), format!("{stem}.EXE")]
    }

    fn old_rar(stem: &str, upper: bool) -> Self {
        Self {
            kind: VolumeKind::RarOld,
            prefix: format!("{stem}."),
            suffix: String::new(),
            width: 2,
            upper,
        }
    }

    fn spanned_zip(stem: &str, upper: bool) -> Self {
        Self {
            kind: VolumeKind::ZipSpanned,
            prefix: format!("{stem}."),
            suffix: String::new(),
            width: 2,
            upper,
        }
    }

    fn letters(&self, text: &str) -> String {
        if self.upper {
            text.to_ascii_uppercase()
        } else {
            text.to_owned()
        }
    }

    /// The name of the volume at `position`; for spanned ZIP the main
    /// volume (`.zip`) is `u64::MAX` (it comes last).
    fn name(&self, position: u64) -> String {
        match self.kind {
            VolumeKind::SevenZip | VolumeKind::Joined | VolumeKind::RarParts => format!(
                "{}{:0width$}{}",
                self.prefix,
                position + 1,
                self.suffix,
                width = self.width
            ),
            VolumeKind::RarOld if position == 0 => {
                format!("{}{}", self.prefix, self.letters("rar"))
            }
            VolumeKind::RarOld => {
                let index = position - 1;
                let letter = char::from(b'r' + u8::try_from(index / 100).unwrap_or(0));
                format!(
                    "{}{}{:02}",
                    self.prefix,
                    self.letters(&letter.to_string()),
                    index % 100
                )
            }
            VolumeKind::ZipSpanned if position == u64::MAX => {
                format!("{}{}", self.prefix, self.letters("zip"))
            }
            VolumeKind::ZipSpanned => {
                format!("{}{}{:02}", self.prefix, self.letters("z"), position + 1)
            }
        }
    }

    /// The position of the main volume.
    fn main_position(&self) -> u64 {
        match self.kind {
            VolumeKind::ZipSpanned => u64::MAX,
            _ => 0,
        }
    }

    /// The position of the volume named `name` in this set, if it is one:
    /// the same pattern, with the letter case of the extension (and of
    /// `part`) ignored, and any width of the number (`part10` follows
    /// `part9`).
    fn position_of(&self, name: &str) -> Option<u64> {
        let (other, position) = Self::parse(name)?;
        let fixed = self.prefix.len().checked_sub(self.prefix_tail())?;
        let same_prefix = other.prefix.len() == self.prefix.len()
            && other.prefix.get(..fixed) == self.prefix.get(..fixed)
            && other
                .prefix
                .get(fixed..)
                .zip(self.prefix.get(fixed..))
                .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right));
        (other.kind == self.kind && same_prefix && other.suffix.eq_ignore_ascii_case(&self.suffix))
            .then_some(position)
    }

    /// How many bytes at the end of the prefix are letters whose case may
    /// differ between volumes (`part`).
    fn prefix_tail(&self) -> usize {
        match self.kind {
            VolumeKind::RarParts => 4,
            _ => 0,
        }
    }
}

/// One volume of an opened set.
#[derive(Clone, Debug)]
pub struct Volume {
    pub name: String,
    pub len: u64,
    id: FileId,
}

/// A multipart archive, opened through its main volume.
#[derive(Clone, Debug)]
pub struct VolumeSet {
    kind: VolumeKind,
    dir: PathBuf,
    /// The volumes in reading order.
    volumes: Arc<[Volume]>,
    /// The index of the main volume in `volumes`.
    main: usize,
}

impl VolumeSet {
    pub fn kind(&self) -> VolumeKind {
        self.kind
    }

    /// The volumes in reading order.
    pub fn volumes(&self) -> &[Volume] {
        &self.volumes
    }

    /// The path of the main volume (what tools are given).
    pub fn main_path(&self) -> PathBuf {
        self.dir.join(self.main_name())
    }

    pub fn main_name(&self) -> &str {
        self.volumes
            .get(self.main)
            .map_or("", |volume| volume.name.as_str())
    }

    /// The size of all volumes together.
    pub fn total_len(&self) -> u64 {
        self.volumes
            .iter()
            .fold(0, |total, volume| total.saturating_add(volume.len))
    }

    /// For a split file ([`VolumeKind::Joined`]): the name of the archive
    /// the parts hold (`backup.tar.gz` of `backup.tar.gz.001`).
    pub fn joined_name(&self) -> Option<&str> {
        (self.kind == VolumeKind::Joined)
            .then(|| extension(self.main_name()).map(|(stem, _)| stem))
            .flatten()
    }

    /// The parts read as one file, from the start
    /// ([`VolumeKind::Joined`]; for other kinds the volumes one after the
    /// other, which is no archive).
    pub fn joined_reader(&self) -> JoinedReader {
        let mut starts = Vec::with_capacity(self.volumes.len());
        let mut start = 0_u64;
        for volume in self.volumes.iter() {
            starts.push(start);
            start = start.saturating_add(volume.len);
        }
        JoinedReader {
            dir: self.dir.clone(),
            volumes: self.volumes.clone(),
            starts: starts.into(),
            total: start,
            position: 0,
            open: None,
        }
    }
}

/// Whether `name` is named like a volume of a set (by name only; for a
/// later volume this says nothing about whether its set exists). The older
/// RAR naming (`name.rar`) and spanned ZIP (`name.zip`) main volumes are
/// ordinary archive names and do not count.
pub fn is_volume_name(name: &str) -> bool {
    Pattern::parse(name).is_some_and(|(pattern, position)| {
        !matches!(
            (pattern.kind, position),
            (VolumeKind::RarOld, 0) | (VolumeKind::ZipSpanned, u64::MAX)
        )
    })
}

/// The kind of set `name` is named like, if any (see [`is_volume_name`]).
pub fn volume_kind(name: &str) -> Option<VolumeKind> {
    Pattern::parse(name).map(|(pattern, _)| pattern.kind)
}

fn exists(dir: &Path, name: &str) -> bool {
    fs::symlink_metadata(dir.join(name)).is_ok()
}

/// `name` parsed as a volume, or as the self-extracting first volume of a
/// RAR set (position 0).
fn parse_any(name: &str) -> Option<(Pattern, u64)> {
    Pattern::parse(name).or_else(|| Pattern::parse_sfx(name).map(|pattern| (pattern, 0)))
}

/// Whether `path` is a regular file that starts like a program (four
/// bytes read).
fn is_program_file(path: &Path) -> bool {
    let mut magic = [0; 4];
    fs::File::open(path)
        .and_then(|mut file| file.read(&mut magic))
        .is_ok_and(|read| super::sfx::is_program(&magic[..read]))
}

/// The name of the main volume of `pattern`'s set in `dir`, if it exists:
/// the usual one, else (RAR sets) a self-extracting first volume
/// (`name.part1.exe`, `name.exe`) that is a program.
fn existing_main(dir: &Path, pattern: &Pattern) -> Option<String> {
    let main = pattern.name(pattern.main_position());
    if exists(dir, &main) {
        return Some(main);
    }
    pattern
        .sfx_main_names()
        .into_iter()
        .find(|name| is_program_file(&dir.join(name)))
}

/// The self-extracting first volume `path` of a RAR set (`name.part1.exe`
/// followed by `name.part2.rar`, or `name.exe` followed by `name.r00`) when
/// its second volume exists: such a program is opened as the whole set
/// (Ctrl+Page Down), while Enter runs it. Names and one `stat`.
pub fn sfx_main(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(Pattern::parse_sfx)
        .is_some_and(|pattern| exists(parent(path), &pattern.name(1)))
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// The main volume of the set the local file `path` is a later volume of,
/// when that main volume exists: the file to open instead of `path`. `None`
/// for main volumes, files that are no volume and later volumes whose main
/// volume is missing. Looks only at names (a few `stat`s).
pub fn main_volume(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let (pattern, position) = Pattern::parse(name)?;
    let main = pattern.main_position();
    if position == main {
        return None;
    }
    // A `name.zip` next to `name.z01` makes a set; `name.rar` (or a
    // self-extracting `name.exe`) next to `name.r00` too.
    existing_main(parent(path), &pattern).map(|main_name| path.with_file_name(main_name))
}

/// Whether the local file `path` belongs to a multipart set lcmd opens: a
/// later volume whose main volume exists ([`main_volume`]), or a main volume
/// with at least one more volume (a split file part `.001` and a 7z volume
/// `.001` also alone; a self-extracting first volume of a RAR set with its
/// second volume). Names only.
pub fn is_set_member(path: &Path) -> bool {
    let Some((pattern, position)) = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(parse_any)
    else {
        return false;
    };
    let main = pattern.main_position();
    let dir = parent(path);
    if position != main {
        return existing_main(dir, &pattern).is_some();
    }
    match pattern.kind {
        VolumeKind::SevenZip | VolumeKind::Joined => true,
        VolumeKind::RarParts | VolumeKind::RarOld => exists(dir, &pattern.name(1)),
        VolumeKind::ZipSpanned => exists(dir, &pattern.name(0)),
    }
}

/// The set whose main volume is the local file `path`. `Ok(None)` when
/// `path` is not named like a volume, or is an ordinary archive (a `.rar`,
/// `.part1.rar` or `.zip` without further volumes). Refused as the
/// [module documentation](self) says.
///
/// # Errors
///
/// A missing volume (also the main one, when `path` is a later volume whose
/// set has none), a later volume ([`VolumeError::NotMain`]), a volume that is
/// not a regular file, too many volumes, or an error reading the folder.
pub fn open(path: &Path) -> Result<Option<VolumeSet>, VolumeError> {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Ok(None);
    };
    let Some((pattern, position)) = parse_any(name) else {
        return Ok(None);
    };
    let dir = parent(path);
    let main = pattern.main_position();
    if position != main {
        if let Some(main_name) = existing_main(dir, &pattern) {
            return Err(VolumeError::NotMain {
                name: name.to_owned(),
                main: main_name,
            });
        }
        let main_name = pattern.name(main);
        if pattern.kind == VolumeKind::RarParts {
            // `name.part2.rar` alone: an ordinary archive name.
            return Ok(None);
        }
        return Err(VolumeError::Missing { name: main_name });
    }
    let first_other = u64::from(pattern.kind != VolumeKind::ZipSpanned);
    // The number of volumes before `name.zip`, from its end record.
    let spanned = if pattern.kind == VolumeKind::ZipSpanned {
        last_disk(path)?
    } else {
        None
    };
    match (pattern.kind, spanned) {
        // A ZIP archive in one file (even with a stray `name.z01` beside it).
        (VolumeKind::ZipSpanned, Some(0)) => return Ok(None),
        (VolumeKind::ZipSpanned, Some(_)) => {}
        (VolumeKind::RarOld | VolumeKind::ZipSpanned, _)
            if !exists(dir, &pattern.name(first_other))
                && !exists(dir, &pattern.name(first_other + 1)) =>
        {
            // An ordinary `name.rar` or `name.zip` (most are): no folder scan.
            return Ok(None);
        }
        _ => {}
    }
    // The other volumes, by position (the main volume's own is known).
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(dir)?.take(MAX_FOLDER_SCAN) {
        let Ok(entry) = entry else { continue };
        let Some(other) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if other == name {
            continue;
        }
        let Some(other_position) = pattern.position_of(&other) else {
            continue;
        };
        if other_position == main || spanned.is_some_and(|disks| other_position >= disks) {
            continue;
        }
        if found.len() as u64 + 1 >= MAX_VOLUMES {
            return Err(VolumeError::TooMany);
        }
        // The name with the pattern's own width wins over another spelling
        // of the same number (`part1` and `part01`).
        if other == pattern.name(other_position) || !found.contains_key(&other_position) {
            found.insert(other_position, other);
        }
    }
    let ordinary = match pattern.kind {
        VolumeKind::SevenZip | VolumeKind::Joined => false,
        VolumeKind::ZipSpanned => spanned.is_none() && found.is_empty(),
        VolumeKind::RarParts | VolumeKind::RarOld => found.is_empty(),
    };
    if ordinary {
        return Ok(None);
    }
    // Spanned ZIP: every volume its end record counts must be there, the
    // last ones too.
    if let Some(disks) = spanned
        && let Some(absent) = (0..disks).find(|position| !found.contains_key(position))
    {
        return Err(VolumeError::Missing {
            name: pattern.name(absent),
        });
    }
    // Positions in reading order: the main volume first (last for spanned
    // ZIP), the others without gaps.
    let mut order = Vec::with_capacity(found.len() + 1);
    if pattern.kind != VolumeKind::ZipSpanned {
        order.push((main, name.to_owned()));
    }
    for (expected, (&found_position, other)) in (first_other..).zip(&found) {
        if found_position != expected {
            return Err(VolumeError::Missing {
                name: pattern.name(expected),
            });
        }
        order.push((found_position, other.clone()));
    }
    let main_index = if pattern.kind == VolumeKind::ZipSpanned {
        order.push((main, name.to_owned()));
        order.len() - 1
    } else {
        0
    };
    let mut volumes = Vec::with_capacity(order.len());
    for (_, volume) in order {
        let volume_path = dir.join(&volume);
        let metadata = if volume == name {
            fs::metadata(&volume_path)?
        } else {
            fs::symlink_metadata(&volume_path)?
        };
        if !metadata.is_file() {
            return Err(VolumeError::NotFile { name: volume });
        }
        volumes.push(Volume {
            id: FileId::of(&volume_path, &metadata)?,
            len: metadata.len(),
            name: volume,
        });
    }
    Ok(Some(VolumeSet {
        kind: pattern.kind,
        dir: dir.to_path_buf(),
        volumes: volumes.into(),
        main: main_index,
    }))
}

/// The number of the disk (volume, from 0) holding the end of central
/// directory record of the ZIP archive `path` (its last 64 KiB are read):
/// 0 for a ZIP archive in one file, the number of `.z01`, `.z02`, …
/// volumes before it for a spanned one. `None` when no record is found or it
/// is a ZIP64 one (whose count is in another record).
fn last_disk(path: &Path) -> io::Result<Option<u64>> {
    const TAIL: u64 = 22 + 0xFFFF;
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let len = size.min(TAIL);
    file.seek(SeekFrom::Start(size - len))?;
    // At most 64 KiB + 21 bytes, a constant bound.
    let mut tail = Vec::new();
    file.take(len).read_to_end(&mut tail)?;
    let record = (0..tail.len().saturating_sub(21)).rev().find_map(|at| {
        let record = tail.get(at..)?;
        let comment = u16::from_le_bytes(record.get(20..22)?.try_into().ok()?);
        (record.starts_with(b"PK\x05\x06") && 22 + usize::from(comment) == record.len())
            .then_some(record)
    });
    Ok(record.and_then(|record| {
        let disk = u16::from_le_bytes(record.get(4..6)?.try_into().ok()?);
        (disk != u16::MAX).then_some(u64::from(disk))
    }))
}

/// The size and modification time of every volume of the set whose main
/// volume is the local file `path` (by consecutive names, stopping at the
/// first missing one; at most [`MAX_VOLUMES`]), for noticing that a volume
/// changed. Empty for files not named like a main volume.
pub fn stamps(path: &Path) -> Vec<(u64, Option<SystemTime>)> {
    let Some((pattern, position)) = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(parse_any)
    else {
        return Vec::new();
    };
    let main = pattern.main_position();
    if position != main {
        return Vec::new();
    }
    let dir = parent(path);
    let first_other = u64::from(pattern.kind != VolumeKind::ZipSpanned);
    let mut stamps = Vec::new();
    for other in first_other..first_other + MAX_VOLUMES {
        match fs::symlink_metadata(dir.join(pattern.name(other))) {
            Ok(metadata) => stamps.push((metadata.len(), metadata.modified().ok())),
            Err(_) => break,
        }
    }
    stamps
}

/// Why a part cannot be read after the set was opened (it changed).
fn changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        gettext("a volume of the multipart archive changed after it was opened"),
    )
}

/// The volumes of a set read one after the other as one file. Each is
/// opened when the position reaches it, checked to be the regular file of
/// the identity and size found when the set was opened.
pub struct JoinedReader {
    dir: PathBuf,
    volumes: Arc<[Volume]>,
    /// Where each volume starts in the joined file.
    starts: Arc<[u64]>,
    total: u64,
    position: u64,
    /// The open volume: its index and file.
    open: Option<(usize, File)>,
}

impl JoinedReader {
    /// The index of the volume holding `position` (< `total`).
    fn volume_at(&self, position: u64) -> usize {
        self.starts
            .partition_point(|&start| start <= position)
            .saturating_sub(1)
    }
}

impl std::fmt::Debug for JoinedReader {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("JoinedReader")
            .field("volumes", &self.volumes.len())
            .field("position", &self.position)
            .finish_non_exhaustive()
    }
}

impl Read for JoinedReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.position >= self.total {
            return Ok(0);
        }
        let index = self.volume_at(self.position);
        let (Some(volume), Some(&start)) = (self.volumes.get(index), self.starts.get(index)) else {
            return Ok(0);
        };
        let offset = self.position - start;
        let file = match &mut self.open {
            Some((open, file)) if *open == index => file,
            _ => {
                let file = super::vdisk::split::open_regular(
                    &self.dir.join(&volume.name),
                    &volume.id,
                    false,
                    changed,
                )?;
                if file.metadata()?.len() != volume.len {
                    return Err(changed());
                }
                &mut self.open.insert((index, file)).1
            }
        };
        file.seek(SeekFrom::Start(offset))?;
        let left = volume.len - offset;
        let len = buffer
            .len()
            .min(usize::try_from(left).unwrap_or(usize::MAX));
        let read = file.read(&mut buffer[..len])?;
        if read == 0 {
            // The volume is shorter than when the set was opened.
            return Err(changed());
        }
        self.position += read as u64;
        Ok(read)
    }
}

impl Seek for JoinedReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(offset) => i128::from(offset),
            SeekFrom::Current(delta) => i128::from(self.position) + i128::from(delta),
            SeekFrom::End(delta) => i128::from(self.total) + i128::from(delta),
        };
        self.position = u64::try_from(target)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek"))?;
        Ok(self.position)
    }
}

#[cfg(test)]
#[path = "volumes_tests.rs"]
mod tests;
