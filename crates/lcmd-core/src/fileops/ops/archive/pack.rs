use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::fileops::fault::{self, Point};
use crate::i18n::gettext;
use crate::jobs::FailureText;
use crate::jobs::{
    ConflictPolicy, ErrorAction, ItemErrors, JobCtx, JobError, JobKind, Operation, Outcome, Plan,
};
use crate::policy::FsOperation;
use crate::unfinished::{self, Unfinished};
use crate::{CancelToken, EntryKind, Location, VfsError};
use lcmd_vfs::ReadOnlyFolders;
use lcmd_vfs::temp::part_prefix;

use super::super::in_place;
use super::disc::ImageKind;
use super::external::run_external_input;
use super::limits::{COPY_BUFFER, MAX_ARCHIVE_ENTRIES};
use super::names::{
    Backslashes, backslash_refusal, checked_name, invalid, io_error, zip_stored_name,
};
use super::time::zip_timestamp;
use super::zip_extract::{encrypt_zip_member, with_utc_mtime};
use super::{
    Pack, PackFormat, PackOptions, SourceItem, XZ_PRESET_EXTREME, allowed, disc, elevated,
    fat_image,
};

/// The sources and everything in them, for an archive type that treats names
/// as `backslashes` says. What it cannot hold for its name goes to `left_out`
/// (a folder with everything in it), and the list is empty when nothing else
/// was there. The first item that cannot be read fails the walk.
pub(super) fn walk_sources(
    sources: &[Location],
    ctx: &JobCtx,
    backslashes: Backslashes,
    left_out: &mut Vec<JobError>,
) -> Result<Vec<SourceItem>, VfsError> {
    walk(
        sources,
        &Walk {
            ctx,
            backslashes,
            ask: false,
        },
        left_out,
    )
}

/// [`walk_sources`] for Pack: an item that cannot be read is asked about
/// (retry, skip, abort) and, when skipped, recorded in `left_out` too.
fn walk_sources_asking(
    sources: &[Location],
    ctx: &JobCtx,
    backslashes: Backslashes,
    left_out: &mut Vec<JobError>,
) -> Result<Vec<SourceItem>, VfsError> {
    walk(
        sources,
        &Walk {
            ctx,
            backslashes,
            ask: true,
        },
        left_out,
    )
}

/// How the sources are listed.
struct Walk<'a> {
    ctx: &'a JobCtx,
    backslashes: Backslashes,
    /// Ask about what cannot be read, instead of failing.
    ask: bool,
}

fn walk(
    sources: &[Location],
    how: &Walk<'_>,
    left_out: &mut Vec<JobError>,
) -> Result<Vec<SourceItem>, VfsError> {
    let mut items = Vec::new();
    for source in sources {
        let Location::Local(path) = source else {
            return Err(VfsError::Unsupported);
        };
        let base = path
            .parent()
            .ok_or_else(|| invalid(path, "source has no parent"))?;
        let mut retries = ItemErrors::default();
        walk_tree(path, base, how, &mut items, left_out, &mut retries)?;
    }
    if items.is_empty() && left_out.is_empty() {
        return Err(invalid(Path::new("archive"), "no input files"));
    }
    if items.len() > MAX_ARCHIVE_ENTRIES {
        return Err(invalid(Path::new("archive"), "entry limit exceeded"));
    }
    Ok(items)
}

/// Adds `root` and everything in it to `items`, named relative to `base`.
/// `retries` are those spent on `root` itself.
fn walk_tree(
    root: &Path,
    base: &Path,
    how: &Walk<'_>,
    items: &mut Vec<SourceItem>,
    left_out: &mut Vec<JobError>,
    retries: &mut ItemErrors,
) -> Result<(), VfsError> {
    let ctx = how.ctx;
    // A selected link is packed as the link too: walkdir would follow it, and
    // its contents would be packed below the link.
    let mut walker = walkdir::WalkDir::new(root)
        .follow_links(false)
        .follow_root_links(false)
        .into_iter();
    while let Some(result) = walker.next() {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        let entry = match result {
            Ok(entry) => entry,
            // A folder that cannot be listed, or (before it is listed at all)
            // a source that cannot be looked up.
            Err(error) => {
                let failed = error.path().unwrap_or(root).to_path_buf();
                let Some(io) = error.io_error() else {
                    return Err(VfsError::Unsupported);
                };
                let error = io_error(&failed, io::Error::new(io.kind(), io.to_string()));
                if !how.ask {
                    return Err(error);
                }
                // Listed again from the start, or left out with what it gave.
                items.retain(|item| !item.path.starts_with(&failed));
                // Listed again, the folder is the root of the walk: an
                // automatic retry of it happens once only.
                let mut fresh = ItemErrors::default();
                let retries = if failed == root {
                    &mut *retries
                } else {
                    &mut fresh
                };
                if ask_source(ctx, &failed, &error, retries, left_out)? {
                    walk_tree(&failed, base, how, items, left_out, retries)?;
                }
                continue;
            }
        };
        let item_path = entry.path().to_path_buf();
        let relative = item_path
            .strip_prefix(base)
            .map_err(|_| invalid(&item_path, "source path is outside its root"))?;
        // Names in the archives lcmd writes are text. A name that is none is
        // left out, so that it does not stop the others from being packed.
        let refused = if relative.to_str().is_none() {
            Some(gettext(
                // Translators: why a file or folder was not packed into an archive; shown after its path.
                "the name is not valid UTF-8, which the archive cannot store",
            ))
        } else {
            backslash_refusal(relative, how.backslashes)
        };
        if let Some(message) = refused {
            left_out.push(JobError {
                location: Location::local(&item_path),
                message: message.into(),
            });
            if entry.file_type().is_dir() {
                walker.skip_current_dir();
            }
            continue;
        }
        let name = checked_name(relative)?;
        let mut item_errors = ItemErrors::default();
        loop {
            match source_item(item_path.clone(), name.clone()) {
                Ok(item) => items.push(item),
                Err(error) => {
                    // Special files are refused, not asked about.
                    if !how.ask || matches!(error, VfsError::InvalidArchive { .. }) {
                        return Err(error);
                    }
                    if ask_source(ctx, &item_path, &error, &mut item_errors, left_out)? {
                        continue;
                    }
                    if entry.file_type().is_dir() {
                        walker.skip_current_dir();
                    }
                }
            }
            break;
        }
    }
    Ok(())
}

/// Asks what to do about the source `path`, which cannot be read for `error`:
/// `true` to try again, `false` when it is left out of the archive. Abort
/// cancels the job.
fn ask_source(
    ctx: &JobCtx,
    path: &Path,
    error: &VfsError,
    item_errors: &mut ItemErrors,
    left_out: &mut Vec<JobError>,
) -> Result<bool, VfsError> {
    let location = Location::local(path);
    let compat = crate::jobs::VfsErrorCompat::of(error, &location);
    match ctx.resolve_error(location.clone(), &compat, item_errors) {
        ErrorAction::Retry => Ok(true),
        ErrorAction::Skip => {
            left_out.push(JobError {
                location,
                message: ctx.error_text(&compat),
            });
            Ok(false)
        }
        ErrorAction::Abort => {
            ctx.cancel.cancel();
            Err(VfsError::Cancelled)
        }
    }
}

/// Opens the file of `item` before anything about it is written, so that one
/// that cannot be opened is left out (`None`) instead of ending the job. After
/// a retry the item is looked up again.
pub(super) fn open_source(
    item: &SourceItem,
    ctx: &JobCtx,
    left_out: &mut Vec<JobError>,
) -> Result<Option<(File, SourceItem)>, VfsError> {
    let mut item = item.clone();
    let mut item_errors = ItemErrors::default();
    loop {
        let opened = File::open(&item.path)
            .and_then(|file| fault::hit(Point::Read, &item.path).map(|()| file));
        match opened {
            Ok(file) => return Ok(Some((file, item))),
            Err(error) => {
                let error = io_error(&item.path, error);
                if !ask_source(ctx, &item.path, &error, &mut item_errors, left_out)? {
                    return Ok(None);
                }
                if let Ok(fresh) = source_item(item.path.clone(), item.name.clone())
                    && matches!(fresh.kind, EntryKind::File)
                {
                    item = fresh;
                }
            }
        }
    }
}

/// The file, folder or link `path` as it is now, to be packed as `name`.
fn source_item(path: PathBuf, name: String) -> Result<SourceItem, VfsError> {
    let metadata = fs::symlink_metadata(&path).map_err(|error| io_error(&path, error))?;
    let kind = if metadata.file_type().is_symlink() {
        let target = fs::read_link(&path).map_err(|error| io_error(&path, error))?;
        EntryKind::Symlink {
            target: target.into_os_string(),
            broken: false,
            to_dir: false,
        }
    } else if metadata.is_dir() {
        EntryKind::Dir
    } else if metadata.is_file() {
        EntryKind::File
    } else {
        return Err(invalid(&path, "special files cannot be packed"));
    };
    Ok(SourceItem {
        name,
        kind,
        size: if metadata.is_file() {
            metadata.len()
        } else {
            0
        },
        mode: file_mode(&metadata),
        modified: metadata.modified().unwrap_or(UNIX_EPOCH),
        path,
    })
}

/// `items` as they are now: a question may have waited since they were listed,
/// and a TAR header must give the size that follows it. One that became another
/// kind of file is refused.
pub(super) fn refreshed(items: Vec<SourceItem>) -> Result<Vec<SourceItem>, VfsError> {
    items
        .into_iter()
        .map(|item| {
            let before = std::mem::discriminant(&item.kind);
            let item = source_item(item.path, item.name)?;
            if std::mem::discriminant(&item.kind) == before {
                Ok(item)
            } else {
                Err(invalid(
                    &item.path,
                    crate::i18n::gettext("source changed while packing"),
                ))
            }
        })
        .collect()
}

#[cfg(unix)]
pub(super) fn file_mode(metadata: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode()
}

#[cfg(not(unix))]
pub(super) fn file_mode(metadata: &fs::Metadata) -> u32 {
    if metadata.is_dir() { 0o755 } else { 0o644 }
}

pub(super) fn pack_plan(items: &[SourceItem]) -> Plan {
    Plan {
        files: items.len() as u64,
        bytes: items.iter().map(|item| item.size).sum(),
    }
}

pub(super) struct ProgressReader<'a, R> {
    pub(super) reader: &'a mut R,
    pub(super) ctx: &'a JobCtx,
    pub(super) total: u64,
    pub(super) item_count: u64,
    pub(super) progress: &'a mut (u64, u64),
    pub(super) current: &'a Path,
}

impl<R: Read> Read for ProgressReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.ctx.cancel.is_cancelled() {
            return Err(io::Error::other(crate::i18n::gettext(
                "archive operation cancelled",
            )));
        }
        self.ctx.wait_if_paused();
        let count = self.reader.read(buffer)?;
        self.progress.0 = self.progress.0.saturating_add(count as u64);
        self.ctx.set_progress(crate::JobProgress {
            files_done: self.progress.1,
            files_total: self.item_count,
            bytes_done: self.progress.0,
            bytes_total: self.total,
            current: Some(Location::local(self.current)),
            ..crate::JobProgress::default()
        });
        Ok(count)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn tar_entry<W: Write>(
    builder: &mut tar::Builder<W>,
    item: &SourceItem,
    ctx: &JobCtx,
    total: u64,
    item_count: u64,
    progress: &mut (u64, u64),
    opened: Option<File>,
    changed: &mut Vec<JobError>,
) -> Result<(), VfsError> {
    if ctx.cancel.is_cancelled() {
        return Err(VfsError::Cancelled);
    }
    ctx.wait_if_paused();
    let path = Path::new(&item.name);
    let mut header = tar::Header::new_gnu();
    header.set_mode(item.mode & 0o7777);
    header.set_mtime(
        item.modified
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    );
    match &item.kind {
        EntryKind::Dir => {
            header.set_entry_type(tar::EntryType::Directory);
            header.set_size(0);
            header
                .set_path(path)
                .map_err(|error| io_error(&item.path, error))?;
            header.set_cksum();
            builder
                .append(&header, io::empty())
                .map_err(|error| io_error(&item.path, error))?;
            progress.1 += 1;
            ctx.set_progress(crate::JobProgress {
                files_done: progress.1,
                files_total: item_count,
                bytes_done: progress.0,
                bytes_total: total,
                current: Some(Location::local(&item.path)),
                ..crate::JobProgress::default()
            });
        }
        EntryKind::Symlink { target, .. } => {
            let target = Path::new(target);
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header
                .set_link_name(target)
                .map_err(|error| io_error(&item.path, error))?;
            header
                .set_path(path)
                .map_err(|error| io_error(&item.path, error))?;
            header.set_cksum();
            builder
                .append(&header, io::empty())
                .map_err(|error| io_error(&item.path, error))?;
            progress.1 += 1;
        }
        EntryKind::File => {
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(item.size);
            header.set_cksum();
            let mut input = match opened {
                Some(file) => file,
                None => File::open(&item.path)
                    .and_then(|file| fault::hit(Point::Read, &item.path).map(|()| file))
                    .map_err(|error| io_error(&item.path, error))?,
            };
            let mut progress_reader = ProgressReader {
                reader: &mut input,
                ctx,
                total,
                item_count,
                progress,
                current: &item.path,
            };
            // Exactly as many bytes as the header says: one more or less and
            // nothing after this member can be read.
            let mut bounded = (&mut progress_reader).take(item.size);
            builder
                .append_data(&mut header, path, &mut bounded)
                .map_err(|error| io_error(&item.path, error))?;
            if bounded.limit() > 0 {
                return Err(changed_while_packing(&item.path));
            }
            note_growth(&mut input, &item.path, changed)?;
            progress.1 += 1;
            ctx.set_progress(crate::JobProgress {
                files_done: progress.1,
                files_total: item_count,
                bytes_done: progress.0,
                bytes_total: total,
                current: Some(Location::local(&item.path)),
                ..crate::JobProgress::default()
            });
        }
        EntryKind::Special => return Err(invalid(&item.path, "special files cannot be packed")),
    }
    ctx.set_progress(crate::JobProgress {
        files_done: progress.1,
        files_total: item_count,
        bytes_done: progress.0,
        bytes_total: total,
        current: Some(Location::local(&item.path)),
        ..crate::JobProgress::default()
    });
    Ok(())
}

/// The error for a source that got shorter while it was packed.
fn changed_while_packing(path: &Path) -> VfsError {
    VfsError::from_io(
        &path.display().to_string(),
        io::Error::new(
            io::ErrorKind::UnexpectedEof,
            crate::i18n::gettext("source changed while packing"),
        ),
    )
}

/// Reports to `changed` a source that holds more than the bytes packed from
/// `input`: the archive has only the start of it.
fn note_growth(input: &mut File, path: &Path, changed: &mut Vec<JobError>) -> Result<(), VfsError> {
    let mut more = [0_u8];
    if input
        .read(&mut more)
        .map_err(|error| io_error(path, error))?
        > 0
    {
        changed.push(JobError {
            location: Location::local(path),
            // Translators: why packing a file is reported as failed; shown after its path.
            message: gettext(
                "the file grew while it was packed; the archive holds only its beginning",
            )
            .into(),
        });
    }
    Ok(())
}

pub(super) fn write_tar<W: Write>(
    writer: W,
    items: &[SourceItem],
    ctx: &JobCtx,
    total: u64,
    progress: &mut (u64, u64),
    left_out: &mut Vec<JobError>,
) -> Result<W, VfsError> {
    let mut builder = tar::Builder::new(writer);
    builder.follow_symlinks(false);
    for item in items {
        let mut opened = None;
        let mut fresh = None;
        if matches!(item.kind, EntryKind::File) {
            let Some((file, item)) = open_source(item, ctx, left_out)? else {
                progress.1 += 1;
                continue;
            };
            opened = Some(file);
            fresh = Some(item);
        }
        tar_entry(
            &mut builder,
            fresh.as_ref().unwrap_or(item),
            ctx,
            total,
            items.len() as u64,
            progress,
            opened,
            left_out,
        )?;
    }
    builder
        .into_inner()
        .map_err(|error| VfsError::from_io(&"tar archive", error))
}

/// Members from this size on get the ZIP64 fields, without which the writer
/// refuses more than 4 GiB. A little below that: data that does not compress
/// grows while it is deflated and encrypted.
pub(super) const ZIP64_MEMBER: u64 = 0xFF00_0000;

pub(super) fn write_pack(
    temporary: &mut tempfile::NamedTempFile,
    items: &[SourceItem],
    options: &PackOptions,
    ctx: &JobCtx,
    total: u64,
    left_out: &mut Vec<JobError>,
) -> Result<(), VfsError> {
    let mut progress = (0_u64, 0_u64);
    let level = options.effective_level();
    let encryption = options.encryption;
    let password = options.password.as_ref();
    match options.format {
        PackFormat::Zip => {
            let file = temporary
                .reopen()
                .map_err(|error| VfsError::from_io(&"temporary archive", error))?;
            let mut zip = zip::ZipWriter::new(file);
            for item in items {
                if ctx.cancel.is_cancelled() {
                    return Err(VfsError::Cancelled);
                }
                ctx.wait_if_paused();
                // Opened before its header is written: what cannot be opened
                // is left out of the archive.
                let mut opened = None;
                let fresh;
                let item = if matches!(item.kind, EntryKind::File) {
                    let Some((file, item)) = open_source(item, ctx, left_out)? else {
                        progress.1 += 1;
                        continue;
                    };
                    opened = Some(file);
                    fresh = item;
                    &fresh
                } else {
                    item
                };
                let directory = matches!(item.kind, EntryKind::Dir);
                let mut name = zip_stored_name(item.name.clone());
                if directory && !name.ends_with('/') {
                    name.push('/');
                }
                let mut mode = item.mode;
                let size = match &item.kind {
                    EntryKind::Symlink { target, .. } => {
                        mode = (mode & 0o7777) | 0o120_000;
                        target.to_string_lossy().len() as u64
                    }
                    _ => item.size,
                };
                let method = if level == 0 {
                    zip::CompressionMethod::Stored
                } else {
                    zip::CompressionMethod::Deflated
                };
                let mut options = zip::write::SimpleFileOptions::default()
                    .compression_method(method)
                    .last_modified_time(zip_timestamp(item.modified))
                    .unix_permissions(mode)
                    .large_file(size >= ZIP64_MEMBER);
                if level > 0 {
                    options = options.compression_level(Some(i64::from(level)));
                }
                let options = with_utc_mtime(options, item.modified)
                    .map_err(|error| invalid(&item.path, error.to_string()))?;
                // File data and symlink targets are encrypted; directories
                // have no data.
                let options = if directory {
                    options
                } else {
                    encrypt_zip_member(options, encryption, password)
                        .map_err(|error| invalid(&item.path, error.to_string()))?
                };
                if directory {
                    zip.add_directory(name, options)
                        .map_err(|error| invalid(&item.path, error.to_string()))?;
                } else if let EntryKind::Symlink { target, .. } = &item.kind {
                    zip.add_symlink(name, target.to_string_lossy(), options)
                        .map_err(|error| invalid(&item.path, error.to_string()))?;
                } else {
                    zip.start_file(name, options)
                        .map_err(|error| invalid(&item.path, error.to_string()))?;
                    match &item.kind {
                        EntryKind::File => {
                            let Some(mut input) = opened.take() else {
                                return Err(invalid(&item.path, "the file was not opened"));
                            };
                            let mut left = size;
                            let mut buffer = vec![0_u8; COPY_BUFFER];
                            while left > 0 {
                                if ctx.cancel.is_cancelled() {
                                    return Err(VfsError::Cancelled);
                                }
                                ctx.wait_if_paused();
                                let len = usize::try_from(left)
                                    .unwrap_or(buffer.len())
                                    .min(buffer.len());
                                let read = input
                                    .read(&mut buffer[..len])
                                    .map_err(|error| io_error(&item.path, error))?;
                                if read == 0 {
                                    return Err(changed_while_packing(&item.path));
                                }
                                zip.write_all(&buffer[..read])
                                    .map_err(|error| io_error(&item.path, error))?;
                                left -= read as u64;
                                progress.0 += read as u64;
                                ctx.set_progress(crate::JobProgress {
                                    files_done: progress.1,
                                    files_total: items.len() as u64,
                                    bytes_done: progress.0,
                                    bytes_total: total,
                                    current: Some(Location::local(&item.path)),
                                    current_bytes_done: size - left,
                                    current_bytes_total: size,
                                    ..crate::JobProgress::default()
                                });
                            }
                            note_growth(&mut input, &item.path, left_out)?;
                        }
                        EntryKind::Dir | EntryKind::Symlink { .. } | EntryKind::Special => {}
                    }
                }
                progress.1 += 1;
                ctx.set_progress(crate::JobProgress {
                    files_done: progress.1,
                    files_total: items.len() as u64,
                    bytes_done: progress.0,
                    bytes_total: total,
                    current: Some(Location::local(&item.path)),
                    ..crate::JobProgress::default()
                });
            }
            let file = zip
                .finish()
                .map_err(|error| invalid(temporary.path(), error.to_string()))?;
            file.sync_all()
                .map_err(|error| io_error(temporary.path(), error))?;
        }
        PackFormat::TarGz => {
            let file = temporary
                .reopen()
                .map_err(|error| VfsError::from_io(&"temporary archive", error))?;
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::new(level));
            let encoder = write_tar(encoder, items, ctx, total, &mut progress, left_out)?;
            encoder
                .finish()
                .and_then(|file| file.sync_all())
                .map_err(|error| io_error(temporary.path(), error))?;
        }
        PackFormat::Tar => {
            let file = temporary
                .reopen()
                .map_err(|error| VfsError::from_io(&"temporary archive", error))?;
            let file = write_tar(file, items, ctx, total, &mut progress, left_out)?;
            file.sync_all()
                .map_err(|error| io_error(temporary.path(), error))?;
        }
        PackFormat::TarBz2 => {
            let file = temporary
                .reopen()
                .map_err(|error| VfsError::from_io(&"temporary archive", error))?;
            let encoder = bzip2::write::BzEncoder::new(file, bzip2::Compression::new(level));
            let encoder = write_tar(encoder, items, ctx, total, &mut progress, left_out)?;
            encoder
                .finish()
                .and_then(|file| file.sync_all())
                .map_err(|error| io_error(temporary.path(), error))?;
        }
        PackFormat::TarXz => {
            let file = temporary
                .reopen()
                .map_err(|error| VfsError::from_io(&"temporary archive", error))?;
            let preset = if options.extreme {
                level | XZ_PRESET_EXTREME
            } else {
                level
            };
            let stream =
                liblzma::stream::Stream::new_easy_encoder(preset, liblzma::stream::Check::Crc64)
                    .map_err(|error| invalid(temporary.path(), error.to_string()))?;
            let encoder = liblzma::write::XzEncoder::new_stream(file, stream);
            let encoder = write_tar(encoder, items, ctx, total, &mut progress, left_out)?;
            encoder
                .finish()
                .and_then(|file| file.sync_all())
                .map_err(|error| io_error(temporary.path(), error))?;
        }
        PackFormat::TarZst => {
            let file = temporary
                .reopen()
                .map_err(|error| VfsError::from_io(&"temporary archive", error))?;
            let encoder = zstd::stream::write::Encoder::new(file, level.cast_signed())
                .map_err(|error| io_error(temporary.path(), error))?;
            let encoder = write_tar(encoder, items, ctx, total, &mut progress, left_out)?;
            encoder
                .finish()
                .and_then(|file| file.sync_all())
                .map_err(|error| io_error(temporary.path(), error))?;
        }
        PackFormat::SevenZip | PackFormat::Rar => {
            return Err(invalid(
                temporary.path(),
                "external archive formats must use their optional backend",
            ));
        }
    }
    Ok(())
}

pub(super) fn common_source_parent(sources: &[Location]) -> Result<PathBuf, VfsError> {
    let mut common = sources
        .first()
        .and_then(|location| match location {
            Location::Local(path) => std::path::absolute(path)
                .ok()
                .and_then(|path| path.parent().map(Path::to_path_buf)),
            _ => None,
        })
        .ok_or(VfsError::Unsupported)?;
    for source in sources {
        let Location::Local(path) = source else {
            return Err(VfsError::Unsupported);
        };
        let path = std::path::absolute(path).map_err(|error| io_error(path, error))?;
        while !path.starts_with(&common) {
            if !common.pop() {
                return Err(invalid(&path, "sources do not share a path root"));
            }
        }
    }
    Ok(common)
}

/// A file for a result that is not complete yet.
pub(super) struct PartialFile {
    pub(super) file: tempfile::NamedTempFile,
    pub(super) unfinished: Unfinished,
}

impl std::ops::Deref for PartialFile {
    type Target = tempfile::NamedTempFile;

    fn deref(&self) -> &Self::Target {
        &self.file
    }
}

impl std::ops::DerefMut for PartialFile {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.file
    }
}

/// A new [`PartialFile`] in `parent`; removed unless it is put in place.
pub(super) fn partial_file(parent: &Path) -> io::Result<PartialFile> {
    let file = tempfile::Builder::new()
        .prefix(&part_prefix())
        .tempfile_in(parent)?;
    let unfinished = unfinished::part(&Location::local(file.path()));
    Ok(PartialFile { file, unfinished })
}

/// Puts the finished `temporary` file in the place of `output`.
///
/// `ready` is asked last, once the new archive is on the disk, whether it may
/// still take the place.
pub(super) fn commit_temp(
    temporary: PartialFile,
    output: &Path,
    ctx: &JobCtx,
    ready: impl FnOnce() -> Result<(), VfsError>,
) -> Result<(), VfsError> {
    finish_temp(temporary, output, ctx, ready, true)
}

/// [`commit_temp`], or for a new archive (no `replace`): what is at `output` by
/// now stays, and the temporary file is removed.
fn finish_temp(
    temporary: PartialFile,
    output: &Path,
    ctx: &JobCtx,
    ready: impl FnOnce() -> Result<(), VfsError>,
    replace: bool,
) -> Result<(), VfsError> {
    if ctx.cancel.is_cancelled() {
        return Err(VfsError::Cancelled);
    }
    // The temporary file was made for its owner alone. The archive keeps the
    // permissions of the file it replaces; a new one gets those of any new file.
    // Not possible on every file system.
    #[cfg(unix)]
    if let Some(permissions) = archive_permissions(output) {
        let _ = temporary.as_file().set_permissions(permissions);
    }
    fault::hit(Point::Close, output)
        .and_then(|()| temporary.as_file().sync_all())
        .map_err(|error| io_error(temporary.path(), error))?;
    // Writing a large archive out takes long: a Cancel meanwhile holds.
    if ctx.cancel.is_cancelled() {
        return Err(VfsError::Cancelled);
    }
    ready()?;
    fault::hit(Point::Rename, output).map_err(|error| io_error(output, error))?;
    if replace {
        let over = output.exists();
        temporary
            .file
            .persist(output)
            .map_err(|error| io_error(output, error.error))?;
        if over {
            ctx.replaced(&Location::local(output));
        }
    } else {
        place_new(temporary, output)?;
    }
    if let Some(parent) = output.parent()
        && let Ok(directory) = File::open(parent)
    {
        let _ = directory.sync_all();
    }
    Ok(())
}

/// Gives `temporary` the name `output`, where nothing is to be.
fn place_new(temporary: PartialFile, output: &Path) -> Result<(), VfsError> {
    let PartialFile {
        file,
        unfinished: _unfinished,
    } = temporary;
    // Closed, and on Windows no longer marked as temporary.
    let path = file
        .into_temp_path()
        .keep()
        .map_err(|error| io_error(output, error.error))?;
    in_place::rename_new(&path, output).map_err(|error| {
        let _ = fs::remove_file(&path);
        if error.kind() == io::ErrorKind::AlreadyExists {
            invalid(output, "destination already exists")
        } else {
            io_error(output, error)
        }
    })
}

/// The permissions for the archive about to be put at `output`: those of the
/// file there now, or else what the umask leaves of a new file.
#[cfg(unix)]
fn archive_permissions(output: &Path) -> Option<fs::Permissions> {
    use std::os::unix::fs::PermissionsExt;

    if let Ok(metadata) = fs::metadata(output) {
        return Some(metadata.permissions());
    }
    let probe = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o666))
        .tempfile_in(output.parent()?)
        .ok()?;
    Some(probe.as_file().metadata().ok()?.permissions())
}

/// Where the changed `archive` is written: the file behind a link, so that the
/// link stays one and its archive is the one that changes.
pub(super) fn archive_file(archive: &Path) -> Result<PathBuf, VfsError> {
    if fs::symlink_metadata(archive).is_ok_and(|found| found.is_symlink()) {
        fs::canonicalize(archive).map_err(|error| io_error(archive, error))
    } else {
        Ok(archive.to_path_buf())
    }
}

impl Pack {
    /// Writes 7z archives and encrypted zip archives with the external `7z`.
    /// The password goes through its standard input, never its arguments.
    fn run_seven_zip(
        &self,
        parent: &Path,
        ctx: &JobCtx,
        left_out: &mut Vec<JobError>,
    ) -> Result<(), VfsError> {
        let common = common_source_parent(&self.sources)?;
        // The names 7z stores: relative to the common folder of all sources.
        let stored = |item: &SourceItem| {
            let absolute =
                std::path::absolute(&item.path).map_err(|error| io_error(&item.path, error))?;
            absolute
                .strip_prefix(&common)
                .map(Path::to_path_buf)
                .map_err(|_| invalid(&item.path, "source path is outside common root"))
        };
        // 7z does not ask: files that cannot be opened are asked about first.
        let mut items = Vec::with_capacity(self.items.len());
        for item in &self.items {
            if ctx.cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            if let Some(message) = backslash_refusal(&stored(item)?, Backslashes::Kept) {
                left_out.push(JobError {
                    location: Location::local(&item.path),
                    message: message.into(),
                });
            } else if !matches!(item.kind, EntryKind::File) {
                items.push(item.clone());
            } else if let Some((_, item)) = open_source(item, ctx, left_out)? {
                items.push(item);
            }
        }
        if !left_out.is_empty() {
            // 7z adds everything in a folder it is given, what was left out
            // too: name the files, and only the folders that are empty.
            items.retain(|item| {
                !matches!(item.kind, EntryKind::Dir)
                    || fs::read_dir(&item.path).is_ok_and(|mut entries| entries.next().is_none())
            });
        }
        // Without a name 7z would add everything in the current folder.
        if items.is_empty() {
            return Ok(());
        }
        let volumes = self.options.volume_size.is_some();
        // Volumes need a scratch directory: 7z writes `name.001`, `name.002`, ...
        let scratch = tempfile::Builder::new()
            .prefix(&part_prefix())
            .tempdir_in(parent)
            .map_err(|error| io_error(parent, error))?;
        let _unfinished = unfinished::part_folder(scratch.path());
        let name = self
            .output
            .file_name()
            .ok_or_else(|| invalid(&self.output, "archive path has no file name"))?;
        // 7z adds ".7z" to a name without an ending: it is given one, and
        // what it writes gets the name asked for.
        let mut stored_as = name.to_os_string();
        if !name.to_string_lossy().to_ascii_lowercase().ends_with(".7z") {
            stored_as.push(".7z");
        }
        let archive = std::path::absolute(scratch.path().join(&stored_as))
            .map_err(|error| io_error(&self.output, error))?;
        let mut arguments = self.options.seven_zip_arguments(&archive);
        for item in &items {
            arguments.push(stored(item)?.into_os_string());
        }
        ctx.set_progress(crate::JobProgress {
            files_total: self.items.len() as u64,
            bytes_total: pack_plan(&items).bytes,
            ..crate::JobProgress::default()
        });
        let mut input = self.options.seven_zip_input();
        let result = run_external_input(
            "7z",
            &arguments,
            Some(&common),
            input.as_deref(),
            &self.output,
            ctx,
        );
        if let Some(input) = input.as_mut() {
            crate::ops::pack_spec::wipe(input);
        }
        result?;
        // 7z says nothing per file: all of them are done when it is.
        ctx.items_done(self.items.len() as u64);
        ctx.publish_progress();
        let mut produced = Vec::new();
        for entry in
            fs::read_dir(scratch.path()).map_err(|error| io_error(scratch.path(), error))?
        {
            let entry = entry.map_err(|error| io_error(scratch.path(), error))?;
            produced.push(entry.file_name());
        }
        produced.sort();
        if produced.is_empty() || (!volumes && produced.len() != 1) {
            return Err(invalid(&self.output, "7z did not create the archive"));
        }
        // "name.7z.001" of a volume keeps its number.
        let wanted = |file: &std::ffi::OsString| {
            let number = file
                .to_string_lossy()
                .strip_prefix(&*stored_as.to_string_lossy())
                .map(str::to_owned);
            match number {
                Some(number) => {
                    let mut wanted = name.to_os_string();
                    wanted.push(number);
                    wanted
                }
                None => file.clone(),
            }
        };
        for file in &produced {
            let target = parent.join(wanted(file));
            if target.exists() {
                return Err(invalid(&target, "destination already exists"));
            }
        }
        for file in &produced {
            let source = scratch.path().join(file);
            // Flushing needs write access on Windows.
            fs::OpenOptions::new()
                .write(true)
                .open(&source)
                .and_then(|file| fault::hit(Point::Close, parent).and_then(|()| file.sync_all()))
                .map_err(|error| io_error(&source, error))?;
        }
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        place_volumes(scratch.path(), parent, &produced, wanted)
    }
}

/// Gives the files `produced` in `scratch` their names in `parent`: all of them
/// or, when one cannot get its name, none. The names were free; what is there by
/// now is not replaced.
fn place_volumes(
    scratch: &Path,
    parent: &Path,
    produced: &[std::ffi::OsString],
    wanted: impl Fn(&std::ffi::OsString) -> std::ffi::OsString,
) -> Result<(), VfsError> {
    for (number, file) in produced.iter().enumerate() {
        let target = parent.join(wanted(file));
        let placed = fault::hit(Point::Rename, &target)
            .and_then(|()| in_place::rename_new(&scratch.join(file), &target));
        if let Err(error) = placed {
            // Back into the scratch folder, which is removed. One that cannot
            // go back stays: it is part of no complete archive.
            for file in &produced[..number] {
                let _ = fs::rename(parent.join(wanted(file)), scratch.join(file));
            }
            return Err(io_error(&target, error));
        }
    }
    Ok(())
}

impl Operation for Pack {
    fn kind(&self) -> JobKind {
        JobKind::Pack
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(&self.sources, Some(Location::local(&self.output)))
    }

    fn locations(&self) -> Option<Vec<Location>> {
        Some(
            self.sources
                .iter()
                .cloned()
                .chain([Location::local(&self.output)])
                .collect(),
        )
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        let folder = self
            .output
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        allowed(ctx, FsOperation::Pack, &self.sources, Some(folder))?;
        self.left_out.clear();
        let mut paths: Vec<&Path> = vec![&self.output];
        paths.extend(self.sources.iter().filter_map(|source| match source {
            Location::Local(path) => Some(path.as_path()),
            _ => None,
        }));
        let backslashes = if self.plugin.is_some() {
            Backslashes::Unknown
        } else {
            Backslashes::Kept
        };
        if elevated::needs_staging(ctx, &paths) {
            let staging = elevated::Staging::new()?;
            self.show_own_paths(&staging, ctx)?;
            let staged = self.staged_sources(&staging, ctx)?;
            self.items = walk_sources_asking(&staged, ctx, backslashes, &mut self.left_out)?;
            self.staging = Some(std::sync::Arc::new(staging));
        } else {
            self.items = walk_sources_asking(&self.sources, ctx, backslashes, &mut self.left_out)?;
        }
        if self.plugin.is_none() {
            self.options
                .validate(ctx.platform.capabilities().seven_zip)
                .map_err(|error| invalid(&self.output, error.to_string()))?;
        }
        Ok(pack_plan(&self.items))
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        // Removed at the end of the run.
        if let Some(staging) = self.staging.take() {
            return self.run_staged(&staging, ctx);
        }
        let mut left_out = self.left_out.clone();
        let result = (|| {
            // Everything was left out: no empty archive is made.
            if self.items.is_empty() {
                return Ok(());
            }
            if let Some(plugin) = &self.plugin {
                return super::plugin_write::pack(
                    plugin,
                    &self.items,
                    &self.output,
                    ctx,
                    &mut left_out,
                );
            }
            let parent = self.output.parent().unwrap_or_else(|| Path::new("."));
            if self.options.uses_seven_zip() {
                return self.run_seven_zip(parent, ctx, &mut left_out);
            }
            let mut temporary = partial_file(parent).map_err(|error| io_error(parent, error))?;
            write_pack(
                &mut temporary,
                &self.items,
                &self.options,
                ctx,
                pack_plan(&self.items).bytes,
                &mut left_out,
            )?;
            // Nothing but skipped items: no empty archive is made.
            if self.items.iter().all(|item| {
                matches!(item.kind, EntryKind::File)
                    && left_out
                        .iter()
                        .any(|error| error.location == Location::local(&item.path))
            }) {
                return Ok(());
            }
            finish_temp(temporary, &self.output, ctx, || Ok(()), false)
        })();
        match result {
            Ok(()) => Outcome::from_results(left_out, Vec::new()),
            Err(VfsError::Cancelled) => Outcome::Cancelled,
            Err(error) => Outcome::Failed(FailureText::of(&error)),
        }
    }
}

impl Pack {
    /// Where the copies of the sources go in `staging` (`src/`), in their order.
    /// 7-Zip stores names relative to the common folder of all sources, so the
    /// copies lie below `src/` as the sources lie below that folder. Other names
    /// start at each source itself: it gets a folder of its own, as two from
    /// different folders may have one name.
    fn staged_places(&self, staging: &elevated::Staging) -> Result<Vec<PathBuf>, VfsError> {
        let folder = staging.folder("src")?;
        let common = if self.plugin.is_none() && self.options.uses_seven_zip() {
            Some(common_source_parent(&self.sources)?)
        } else {
            None
        };
        self.sources
            .iter()
            .enumerate()
            .map(|(index, source)| {
                let Location::Local(path) = source else {
                    return Err(VfsError::Unsupported);
                };
                let name = path
                    .file_name()
                    .ok_or_else(|| invalid(path, "source has no name"))?;
                let Some(common) = &common else {
                    return Ok(folder.join(index.to_string()).join(name));
                };
                let absolute = std::path::absolute(path).map_err(|error| io_error(path, error))?;
                absolute
                    .strip_prefix(common)
                    .map(|relative| folder.join(relative))
                    .map_err(|_| invalid(path, "source path is outside common root"))
            })
            .collect()
    }

    /// Has the job name what it stages as the sources and the output.
    fn show_own_paths(&self, staging: &elevated::Staging, ctx: &JobCtx) -> Result<(), VfsError> {
        let parent = self
            .output
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        // The folders above the copies (7-Zip keeps them in its names).
        let common = common_source_parent(&self.sources).unwrap_or_else(|_| parent.to_path_buf());
        ctx.show_as(&staging.folder("src")?, &common);
        for (source, place) in self.sources.iter().zip(self.staged_places(staging)?) {
            if let Location::Local(source) = source {
                ctx.show_as(&place, source);
            }
        }
        // Volumes are named after the archive, next to it.
        let out = staging.folder("out")?;
        if let Some(name) = self.output.file_name() {
            ctx.show_as(&out.join(name), &self.output);
        }
        ctx.show_as(&out, parent);
        Ok(())
    }

    /// Reads the sources through the elevation helper into `staging`; the
    /// staged sources.
    fn staged_sources(
        &self,
        staging: &elevated::Staging,
        ctx: &JobCtx,
    ) -> Result<Vec<Location>, VfsError> {
        let places = self.staged_places(staging)?;
        for (index, (source, place)) in self.sources.iter().zip(&places).enumerate() {
            // Copied with a folder that is a source as well.
            let copied = places.iter().enumerate().any(|(other, above)| {
                other != index && place.starts_with(above) && (place != above || other < index)
            });
            if copied {
                continue;
            }
            if let Some(parent) = place.parent() {
                fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
            }
            let vfs = ctx.registry.resolve(source);
            elevated::download(vfs.as_ref(), source, place, ctx)?;
        }
        Ok(places.into_iter().map(Location::Local).collect())
    }

    /// Packs the staged sources into `staging` (`out/`) and copies the archive
    /// (or its volumes) next to the output through the elevation helper.
    fn run_staged(&self, staging: &elevated::Staging, ctx: &mut JobCtx) -> Outcome {
        let (out, name) = match (staging.folder("out"), self.output.file_name()) {
            (Ok(out), Some(name)) => (out, name.to_owned()),
            (Err(error), _) => return Outcome::Failed(FailureText::of(&error)),
            (_, None) => {
                return Outcome::Failed(
                    invalid(&self.output, "the archive has no name")
                        .to_string()
                        .into(),
                );
            }
        };
        let places = match self.staged_places(staging) {
            Ok(places) => places,
            Err(error) => return Outcome::Failed(FailureText::of(&error)),
        };
        let mut inner = Self {
            sources: places.iter().map(Location::local).collect(),
            output: out.join(name),
            options: self.options.clone(),
            plugin: self.plugin.clone(),
            items: self.items.clone(),
            left_out: self.left_out.clone(),
            staging: None,
        };
        // What was left out is named by the sources, not by their copies.
        let packed =
            places
                .iter()
                .zip(&self.sources)
                .fold(inner.run(ctx), |outcome, (place, source)| match source {
                    Location::Local(source) => outcome.with_locations_of(place, source),
                    _ => outcome,
                });
        let packed = match packed {
            Outcome::Failed(message) => Outcome::Failed(elevated::staging_failure(message)),
            packed => packed,
        };
        // Partly done: the archive is there, without what was skipped.
        if !matches!(packed, Outcome::Ok | Outcome::Partial { .. }) {
            return packed;
        }
        let parent = self
            .output
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        // Before the archive is copied for nothing.
        if let Err(error) = refuse_existing(&out, parent, ctx) {
            return Outcome::Failed(FailureText::of(&error));
        }
        match upload_new(&out, parent, ctx) {
            Outcome::Ok => packed,
            failed => failed,
        }
    }
}

/// Refuses to replace a file in `parent` by one of the same name in the staging
/// folder `out`: the names of volumes are not known before they are written.
fn refuse_existing(out: &Path, parent: &Path, ctx: &JobCtx) -> Result<(), VfsError> {
    for entry in fs::read_dir(out).map_err(|error| io_error(out, error))? {
        let entry = entry.map_err(|error| io_error(out, error))?;
        let target = parent.join(entry.file_name());
        let location = Location::local(&target);
        let vfs = ctx.registry.resolve(&location);
        if vfs.stat_with_cancel(&location, &ctx.cancel).is_ok() {
            return Err(invalid(&target, "destination already exists"));
        }
    }
    Ok(())
}

/// Copies the files of the staging folder `out` (an archive or its volumes) into
/// `parent`, all of them or none, and replaces nothing there: they are copied
/// into a new folder first and get their names by a rename that never replaces,
/// which the helper has too.
fn upload_new(out: &Path, parent: &Path, ctx: &mut JobCtx) -> Outcome {
    let mut names = Vec::new();
    let listed = fs::read_dir(out).and_then(|entries| {
        for entry in entries {
            names.push(entry?.file_name());
        }
        Ok(())
    });
    if let Err(error) = listed {
        return Outcome::Failed(FailureText::of(&io_error(out, error)));
    }
    names.sort();
    // Nothing was written: every item was skipped.
    if names.is_empty() {
        return Outcome::Ok;
    }
    let vfs = ctx.registry.resolve(&Location::local(parent));
    // An archive's own folder may be below one that does not exist yet.
    let made = elevated::create_missing(ctx, vfs.as_ref(), &Location::local(parent))
        .and_then(|()| new_scratch(parent, vfs.as_ref(), ctx));
    let scratch = match made {
        Ok(scratch) => scratch,
        Err(error) => return Outcome::Failed(FailureText::of(&error)),
    };
    let _unfinished = unfinished::part_folder(&scratch);
    let copied = elevated::upload(out, &scratch, ConflictPolicy::Overwrite, ctx);
    let outcome = match copied {
        Outcome::Ok if ctx.cancel.is_cancelled() => Outcome::Cancelled,
        Outcome::Ok => match give_names(&scratch, parent, &names, vfs.as_ref()) {
            Ok(()) => Outcome::Ok,
            Err(error) => Outcome::Failed(FailureText::of(&error)),
        },
        failed => failed,
    };
    // Empty when all got their names. Removed also after a cancel.
    let _ = vfs.remove_tree(
        &Location::local(&scratch),
        ReadOnlyFolders::MakeWritable,
        &CancelToken::default(),
    );
    outcome
}

/// A folder in `parent` that only this job writes into.
fn new_scratch(parent: &Path, vfs: &dyn crate::Vfs, ctx: &JobCtx) -> Result<PathBuf, VfsError> {
    let mut last = VfsError::already_exists(&Location::local(parent));
    for number in 0..100 {
        let scratch = parent.join(format!("{}{}-{number}", part_prefix(), ctx.id));
        match vfs.create_dir(&Location::local(&scratch)) {
            Ok(()) => return Ok(scratch),
            Err(error) if error.is_already_exists() => last = error,
            Err(error) => return Err(error),
        }
    }
    Err(last)
}

/// [`place_volumes`] through the backend `vfs`.
fn give_names(
    scratch: &Path,
    parent: &Path,
    names: &[std::ffi::OsString],
    vfs: &dyn crate::Vfs,
) -> Result<(), VfsError> {
    let at = |folder: &Path, name: &std::ffi::OsString| Location::local(folder.join(name));
    for (number, name) in names.iter().enumerate() {
        if let Err(error) = vfs.rename_new(&at(scratch, name), &at(parent, name)) {
            // Back into the scratch folder, which is removed.
            for name in &names[..number] {
                let _ = vfs.rename(&at(parent, name), &at(scratch, name));
            }
            return Err(error);
        }
    }
    Ok(())
}

/// RAR is read-only: adding to or deleting from a RAR archive is refused with a clear message.
pub(super) fn refuse_rar_write(archive: &Path, format: PackFormat) -> Result<(), VfsError> {
    if format == PackFormat::Rar {
        return Err(invalid(archive, crate::vfs::rar::READ_ONLY_MESSAGE));
    }
    Ok(())
}

/// Disc and disk images are read-only: adding to or deleting from one is refused.
pub(super) fn refuse_disc_write(archive: &Path) -> Result<(), VfsError> {
    match disc::disc_kind(archive) {
        Some(ImageKind::SquashFs) => Err(invalid(
            archive,
            crate::i18n::gettext(crate::vfs::archive::vdisk::SQUASHFS_WRITE_MESSAGE),
        )),
        Some(ImageKind::Fat | ImageKind::Disk(_)) => {
            Err(invalid(archive, fat_image::READ_ONLY_MESSAGE))
        }
        Some(_) => Err(invalid(archive, disc::READ_ONLY_MESSAGE)),
        None => Ok(()),
    }
}

/// Adding to or deleting from a multipart or self-extracting archive is
/// refused: rewriting it would put the whole archive into one volume, or
/// drop the program before it.
pub(super) fn refuse_volume_write(archive: &Path) -> Result<(), VfsError> {
    match crate::vfs::archive::update_refusal(archive) {
        Some(reason) => Err(invalid(archive, reason)),
        None => Ok(()),
    }
}
