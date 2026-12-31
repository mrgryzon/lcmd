//! Unpacking chosen files of a ZIP or TAR archive into a private folder, for
//! things lcmd installs from an archive someone else made (a skin). Outside
//! the job queue, with nobody to ask.
//!
//! This is not a second extractor: [`unpack`] is the one of Unpack
//! ([`extract_zip`], [`extract_tar`]) with a selection. What comes before it
//! only looks: [`members`] lists the archive under tight [`Bounds`] and refuses
//! what Unpack would rename, resolve or ask about, so that the caller can
//! select regular files with plain names and nothing else. No link, device or
//! folder entry is ever selected, so none is created from the archive.
//!
//! The archive is first copied ([`copy_file`]) into the private folder, so
//! that what was listed is what is unpacked.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::VfsError;
use crate::jobs::{ConflictPolicy, JobCtx};
use crate::vfs::archive::member_names::MemberNames;

use super::PackFormat;
use super::conflicts::Destination;
use super::conflicts::{Conflicts, Folding};
use super::detect::detect_format;
use super::extract::{open_regular_nofollow, set_metadata, write_extracted};
use super::limits::{Budgeted, Limits, ensure_free_space};
use super::names::{invalid, io_error, safe_member};
use super::tar_extract::{extract_tar, with_tar_stream};
use super::zip_code_page;
use super::zip_extract::{extract_zip, zip_item};

/// How much of an archive is taken.
#[derive(Clone, Copy, Debug)]
#[allow(clippy::struct_field_names)] // Three limits.
pub(crate) struct Bounds {
    /// Members, folders included.
    pub max_entries: usize,
    /// The declared sizes together, and the archive file itself.
    pub max_bytes: u64,
    /// The most folders above a file, a folder itself included. What is
    /// done with the names later costs as much as their depth squared.
    pub max_depth: usize,
}

/// Why an archive or a file is not taken.
#[derive(Debug)]
pub(crate) enum Refusal {
    /// Not a ZIP or TAR archive.
    Unsupported,
    /// A name that is absolute, climbs out, or cannot be used as it is.
    UnsafeName(String),
    /// Two members that cannot both be there.
    Clash(String),
    /// A member needs a password.
    Encrypted,
    TooMany,
    TooLarge,
    TooDeep,
    Failed(VfsError),
}

impl From<VfsError> for Refusal {
    fn from(error: VfsError) -> Self {
        Self::Failed(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemberKind {
    File,
    Folder,
    /// A symbolic or hard link.
    Link,
    /// A device, pipe, socket or unknown type.
    Special,
}

#[derive(Clone, Debug)]
pub(crate) struct Member {
    /// Plain components only.
    pub path: PathBuf,
    pub kind: MemberKind,
    pub size: u64,
}

/// What a tar stream may hold besides the data: headers and padding.
const TAR_OVERHEAD: u64 = 8 * 1024 * 1024;
/// Headers of a TAR per member (long names and PAX records have their own).
const HEADERS_PER_MEMBER: usize = 4;

/// Copies the regular file `from` to `to`, at most `max` bytes, and returns
/// its size. A link at `from` is not followed.
pub(crate) fn copy_file(from: &Path, to: &Path, max: u64, ctx: &JobCtx) -> Result<u64, Refusal> {
    // A pipe or device must not even be opened.
    if !fs::symlink_metadata(from)
        .map_err(|error| io_error(from, error))?
        .is_file()
    {
        return Err(Refusal::Failed(invalid(from, "not a regular file")));
    }
    let file = open_regular_nofollow(from).map_err(|error| io_error(from, error))?;
    let metadata = file.metadata().map_err(|error| io_error(from, error))?;
    if !metadata.is_file() {
        return Err(Refusal::Failed(invalid(from, "not a regular file")));
    }
    if metadata.len() > max {
        return Err(Refusal::TooLarge);
    }
    write_extracted(
        file,
        metadata.len(),
        &Destination::replacing(to.to_path_buf()),
        from,
        0o644,
        None,
        None,
        ctx,
        &mut (0, 0),
    )?;
    Ok(metadata.len())
}

/// The members read so far, checked one by one.
struct Listing {
    bounds: Bounds,
    names: MemberNames,
    members: Vec<Member>,
    bytes: u64,
}

impl Listing {
    fn new(bounds: Bounds, names: MemberNames) -> Self {
        Self {
            bounds,
            names,
            members: Vec::new(),
            bytes: 0,
        }
    }

    /// Takes the member stored as `raw`. `is_dir` is what Unpack places it by.
    fn add(
        &mut self,
        raw: &[u8],
        is_dir: bool,
        kind: MemberKind,
        size: u64,
    ) -> Result<(), Refusal> {
        let shown = || String::from_utf8_lossy(raw).into_owned();
        let Ok(text) = std::str::from_utf8(raw) else {
            return Err(Refusal::UnsafeName(shown()));
        };
        let text = text.replace('\\', "/");
        // `./`, the folder a TAR was made from.
        if is_dir && !text.starts_with('/') && text.split('/').all(|part| matches!(part, "" | "."))
        {
            return Ok(());
        }
        // Before anything is made of the name.
        let parts = text
            .split('/')
            .filter(|part| !matches!(*part, "" | "."))
            .count();
        if parts.saturating_sub(usize::from(!is_dir)) > self.bounds.max_depth {
            return Err(Refusal::TooDeep);
        }
        let safe = safe_member(&text).map_err(|_| Refusal::UnsafeName(shown()))?;
        let placement = self
            .names
            .place_tracked(raw, is_dir)
            .map_err(|_| Refusal::UnsafeName(shown()))?;
        // Unpack must put it exactly where its name says.
        if placement.path != safe {
            return Err(Refusal::Clash(shown()));
        }
        if self.members.len() >= self.bounds.max_entries {
            return Err(Refusal::TooMany);
        }
        if kind == MemberKind::File {
            self.bytes = self.bytes.saturating_add(size);
            if self.bytes > self.bounds.max_bytes {
                return Err(Refusal::TooLarge);
            }
        }
        self.members.push(Member {
            path: safe,
            kind,
            size,
        });
        Ok(())
    }
}

/// The format and members of the archive `copy`, chosen by the user as
/// `named`.
pub(crate) fn members(
    copy: &Path,
    named: &Path,
    bounds: Bounds,
    ctx: &JobCtx,
) -> Result<(PackFormat, Vec<Member>), Refusal> {
    let mut file = File::open(copy).map_err(|error| io_error(copy, error))?;
    let compressed = file
        .metadata()
        .map_err(|error| io_error(copy, error))?
        .len();
    let format = detect_format(named, &mut file).map_err(|_| Refusal::Unsupported)?;
    let listing = match format {
        PackFormat::Zip => zip_members(copy, file, bounds, ctx)?,
        PackFormat::Tar
        | PackFormat::TarGz
        | PackFormat::TarBz2
        | PackFormat::TarXz
        | PackFormat::TarZst => tar_members(copy, format, bounds, ctx)?,
        PackFormat::SevenZip | PackFormat::Rar => return Err(Refusal::Unsupported),
    };
    Limits::DEFAULT.check(copy, listing.bytes, compressed)?;
    Ok((format, listing.members))
}

fn zip_members(path: &Path, file: File, bounds: Bounds, ctx: &JobCtx) -> Result<Listing, Refusal> {
    let mut zip = zip::ZipArchive::new(Box::new(file) as super::detect::ArchiveInput)
        .map_err(|error| invalid(path, error.to_string()))?;
    if zip.len() > bounds.max_entries {
        return Err(Refusal::TooMany);
    }
    let code_page = zip_code_page(ctx);
    let mut listing = Listing::new(bounds, MemberNames::native());
    for index in 0..zip.len() {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled.into());
        }
        let item = zip_item(&mut zip, index, path, code_page)?;
        if item.encrypted {
            return Err(Refusal::Encrypted);
        }
        let type_bits = item.mode.unwrap_or(0) & 0o170_000;
        let kind = match type_bits {
            0 | 0o100_000 | 0o040_000 if item.is_dir || type_bits == 0o040_000 => {
                MemberKind::Folder
            }
            0 | 0o100_000 => MemberKind::File,
            0o120_000 => MemberKind::Link,
            _ => MemberKind::Special,
        };
        listing.add(&item.name, item.names_dir(), kind, item.size)?;
    }
    Ok(listing)
}

fn tar_members(
    path: &Path,
    format: PackFormat,
    bounds: Bounds,
    ctx: &JobCtx,
) -> Result<Listing, Refusal> {
    let mut listing = Listing::new(bounds, MemberNames::native().replacing());
    let mut refused = None;
    let cap = bounds.max_bytes.saturating_add(TAR_OVERHEAD);
    let read = with_tar_stream(path, format, Limits::DEFAULT, |reader| {
        // Unlike Unpack, the stream may not be long at all.
        let (reader, exceeded) = Budgeted::new(reader, cap);
        let result = read_tar(path, reader, &mut listing, ctx);
        if exceeded.get() {
            refused = Some(Refusal::TooLarge);
            return Ok(());
        }
        refused = result?;
        Ok(())
    });
    if let Some(refusal) = refused {
        return Err(refusal);
    }
    read?;
    Ok(listing)
}

/// Lists the TAR stream into `listing`; `Ok(Some)` is why it is refused.
fn read_tar<R: Read>(
    path: &Path,
    reader: R,
    listing: &mut Listing,
    ctx: &JobCtx,
) -> Result<Option<Refusal>, VfsError> {
    let damaged = |error: std::io::Error| invalid(path, error.to_string());
    let mut archive = tar::Archive::new(reader);
    let entries = archive.entries().map_err(damaged)?.raw(true);
    let mut extensions = crate::tar_headers::Extensions::default();
    let headers = listing
        .bounds
        .max_entries
        .saturating_mul(HEADERS_PER_MEMBER);
    for (index, entry) in entries.enumerate() {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        if index >= headers {
            return Ok(Some(Refusal::TooMany));
        }
        let mut entry = entry.map_err(damaged)?;
        if extensions
            .absorb(&mut entry)
            .map_err(|error| invalid(path, error.to_string()))?
        {
            continue;
        }
        let resolved = extensions
            .resolve(&entry)
            .map_err(|error| invalid(path, error.to_string()))?;
        let entry_type = entry.header().entry_type();
        let kind = if entry_type.is_dir() {
            MemberKind::Folder
        } else if entry_type.is_file() {
            MemberKind::File
        } else if entry_type.is_symlink() || entry_type.is_hard_link() {
            MemberKind::Link
        } else {
            MemberKind::Special
        };
        if let Err(refusal) = listing.add(&resolved.path, entry_type.is_dir(), kind, entry.size()) {
            return Ok(Some(refusal));
        }
    }
    Ok(None)
}

/// Unpacks `files`, members of the kind [`MemberKind::File`] that [`members`]
/// listed, into the new folder `root`, with the extractor and checks of
/// Unpack. None of them is executable afterwards.
pub(crate) fn unpack(
    copy: &Path,
    format: PackFormat,
    root: &Path,
    files: &[PathBuf],
    bytes: u64,
    ctx: &JobCtx,
) -> Result<(), Refusal> {
    ensure_free_space(ctx, root, bytes)?;
    fs::create_dir_all(root).map_err(|error| io_error(root, error))?;
    let mut conflicts = Conflicts::new(ConflictPolicy::Skip, Folding::Real);
    let mut skipped = Vec::new();
    if format == PackFormat::Zip {
        extract_zip(
            copy,
            root,
            Some(files),
            &mut conflicts,
            Limits::DEFAULT,
            ctx,
            &mut skipped,
        )?;
    } else {
        extract_tar(
            copy,
            format,
            root,
            Some(files),
            &mut conflicts,
            Limits::DEFAULT,
            ctx,
            &mut skipped,
        )?;
    }
    if !skipped.is_empty() || !conflicts.errors.is_empty() || !conflicts.links.is_empty() {
        return Err(invalid(copy, "not every file could be unpacked").into());
    }
    for file in files {
        let path = root.join(file);
        if !fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
            return Err(invalid(copy, "not every file could be unpacked").into());
        }
        set_metadata(&path, 0o644, None)?;
    }
    Ok(())
}
