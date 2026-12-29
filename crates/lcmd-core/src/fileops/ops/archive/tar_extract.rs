use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use crate::fileops::left_out_links::{leads_outside, target_not_unpacked, target_unusable};
use crate::i18n::gettext;
use crate::jobs::{JobCtx, Plan};
use crate::tar_headers::{WithoutSparseMaps, has_sparse_blocks};
use crate::{Location, VfsError};

use super::PackFormat;
use super::additions::{Existing, Members};
use super::conflicts::Conflicts;
use super::detect::{ArchiveInput, archive_len, open_archive_input};
use super::disc::create_links;
use super::extract::PendingLink;
use super::left_out::{leaves_archive, link_target};
use super::limits::{Budgeted, Limits, MAX_ARCHIVE_ENTRIES, ratio_exceeded};
use super::names::{invalid, io_error, placed_member, selected_path};
use super::tar_copies::{Copies, FileCopy};
use super::zip_extract::ZipItem;
use super::{Stored, zip_code_page};
use crate::vfs::archive::member_names::MemberNames;
use crate::vfs::archive::{Codec, is_trailing_data};

#[allow(clippy::too_many_arguments)]
pub(super) fn decode_tar<R: Read>(
    path: &Path,
    reader: R,
    root: &Path,
    selected: Option<&[PathBuf]>,
    conflicts: &mut Conflicts,
    limits: Limits,
    ctx: &JobCtx,
    progress: &mut (u64, u64),
    skipped: &mut Vec<Location>,
) -> Result<u64, VfsError> {
    let mut archive = tar::Archive::new(reader);
    let entries = archive
        .entries()
        .map_err(|error| invalid(path, error.to_string()))?
        .raw(true);
    let mut copies = Copies::default();
    let mut total = 0_u64;
    let compressed_size = fs::metadata(path)
        .map_err(|error| io_error(path, error))?
        .len();
    // The declared sizes of what is written (hard link copies included)
    // against the archive's size; the stream itself is `Budgeted`.
    let check_total = |total: u64| limits.check(path, total, compressed_size);
    let mut count = 0;
    let mut extensions = crate::tar_headers::Extensions::default();
    // The names the browser shows (a member stored again replaces the earlier).
    let mut names = MemberNames::native().replacing();
    for result in entries {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        count += 1;
        if count > MAX_ARCHIVE_ENTRIES {
            return Err(invalid(path, "archive entry limit exceeded"));
        }
        let mut entry = result.map_err(|error| {
            if ctx.cancel.is_cancelled() {
                VfsError::Cancelled
            } else {
                invalid(path, error.to_string())
            }
        })?;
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
        let Some(member) = placed_member(&mut names, &resolved.path, entry_type.is_dir(), path)?
        else {
            if selected.is_none() {
                skipped.push(Location::local(path));
            }
            continue;
        };
        if member.as_os_str().is_empty() || !selected_path(selected, &member) {
            continue;
        }
        let mode = entry.header().mode().unwrap_or(0o644);
        let modified = entry
            .header()
            .mtime()
            .ok()
            .map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds));
        // The file a hard link stands for: also an older copy of the member the
        // link replaces, so it is looked up first.
        let linked = if entry_type.is_hard_link() {
            resolved
                .link
                .as_deref()
                .and_then(|bytes| names.lookup(bytes))
        } else {
            None
        };
        let source = linked
            .as_deref()
            .and_then(|name| copies.file(name))
            .and_then(|file| file.open(root).map(|input| (input, file.clone())));
        if source.is_some() && linked.as_ref() == Some(&member) {
            // A hard link to its own name: the file is there.
            continue;
        }
        // Asked before this copy takes the place of the one before.
        let linked_left_out = linked
            .as_deref()
            .is_some_and(|name| copies.is_left_out(name));
        let Some(earlier) = copies.next_copy(&member, &mut conflicts.links) else {
            continue;
        };
        let Some(target) = conflicts.place(root, &member, path, ctx, skipped)? else {
            continue;
        };
        ctx.note_member_name(&resolved.path, &member);
        if !conflicts.parent(root, &target)? {
            copies.failed(member);
            continue;
        }
        if entry_type.is_dir() {
            // The last copy of a folder counts.
            let stored = Stored {
                mode,
                times: modified.into(),
            };
            if !conflicts.directory(&target, Some(stored))? {
                copies.failed(member);
            }
        } else if entry_type.is_hard_link() {
            let Some((input, file)) = source else {
                let name = resolved.link.as_deref().unwrap_or_default();
                let reason = if linked_left_out {
                    Some(target_not_unpacked(&String::from_utf8_lossy(name)))
                } else if name.is_empty() {
                    Some(target_unusable())
                } else {
                    leaves_archive(name).then(|| leads_outside(&String::from_utf8_lossy(name)))
                };
                if let Some(reason) = reason {
                    copies.leave_out(member, reason, earlier, &mut conflicts.links);
                    continue;
                }
                // Not extracted (not yet, not selected or skipped by the
                // conflict policy), or no longer the regular file written for
                // it.
                copies.skip(member, &target, earlier, skipped);
                continue;
            };
            total = total
                .checked_add(file.size)
                .ok_or_else(|| invalid(path, "archive size overflow"))?;
            check_total(total)?;
            let copy = FileCopy {
                member,
                target,
                size: file.size,
                mode: file.mode,
                modified: file.modified,
            };
            copies.write(
                input, copy, earlier, root, path, conflicts, ctx, progress, skipped,
            )?;
        } else if entry_type.is_symlink() {
            match link_target(&member, resolved.link.as_deref().unwrap_or_default()) {
                Ok(target) => copies.link(PendingLink {
                    member,
                    target,
                    modified,
                    earlier,
                }),
                Err(reason) => {
                    copies.leave_out(member, reason, earlier, &mut conflicts.links);
                }
            }
        } else if entry_type.is_file() {
            let size = entry.size();
            total = total
                .checked_add(size)
                .ok_or_else(|| invalid(path, "archive size overflow"))?;
            check_total(total)?;
            let copy = FileCopy {
                member,
                target,
                size,
                mode,
                modified,
            };
            copies.write(
                &mut entry, copy, earlier, root, path, conflicts, ctx, progress, skipped,
            )?;
        } else {
            // FIFOs, devices, sockets and unknown types are never created, and
            // sparse files are not supported.
            if entry_type.is_gnu_sparse() {
                conflicts.sparse.insert(target.clone());
            }
            copies.skip(member, &target, earlier, skipped);
        }
    }
    extensions
        .finish()
        .map_err(|error| invalid(path, error.to_string()))?;
    let links = copies.take_links();
    create_links(root, path, links, conflicts, ctx, skipped, progress)?;
    copies.drop_outdated(skipped);
    conflicts.finish_folders()?;
    finish_stream(archive.into_inner(), path, ctx)?;
    Ok(total)
}

/// Reads what follows the end of the TAR archive in its stream to the end, so
/// that the decompressor checks every compressed stream (`reader`'s budget, if
/// it has one, bounds how much there is).
///
/// Data in the file after the last compressed stream is not an error: the
/// browser does not get there either, and `gzip` and `tar` ignore it. Before
/// the end of the archive it is one, as members may be missing.
pub(super) fn finish_stream(
    mut reader: impl Read,
    path: &Path,
    ctx: &JobCtx,
) -> Result<(), VfsError> {
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(error) if is_trailing_data(&error) => return Ok(()),
            Err(error) => return Err(invalid(path, error.to_string())),
        }
    }
}

/// The TAR stream of a (compressed) TAR archive file, read as the browser
/// reads it: all compressed streams one after the other ([`Codec::decoder`]).
pub(super) fn tar_stream(
    path: &Path,
    format: PackFormat,
    file: ArchiveInput,
) -> Result<Box<dyn Read + Send>, VfsError> {
    let codec = match format {
        PackFormat::Tar => Codec::None,
        PackFormat::TarGz => Codec::Gzip,
        PackFormat::TarBz2 => Codec::Bzip2,
        PackFormat::TarXz => Codec::Xz,
        PackFormat::TarZst => Codec::Zstd,
        PackFormat::SevenZip | PackFormat::Rar => {
            return Err(invalid(
                path,
                "external archive format requires its backend",
            ));
        }
        PackFormat::Zip => return Err(invalid(path, "invalid tar format")),
    };
    codec
        .decoder(file)
        .map_err(|error| invalid(path, error.to_string()))
}

/// Runs `decode` on the TAR stream of the archive file `path`, which may
/// decompress to no more than the [`Limits`] budget of the file's size. The
/// maps of sparse files in many pieces are left out, so members can be read
/// from it but not copied into another archive.
pub(super) fn with_tar_stream<T>(
    path: &Path,
    format: PackFormat,
    limits: Limits,
    decode: impl FnOnce(WithoutSparseMaps<Budgeted<Box<dyn Read + Send>>>) -> Result<T, VfsError>,
) -> Result<T, VfsError> {
    let (file, compressed_size) = open_archive_input(path)?;
    let stream = tar_stream(path, format, file)?;
    let (reader, exceeded) = Budgeted::new(stream, limits.budget(compressed_size));
    decode(WithoutSparseMaps::new(reader)).map_err(|error| {
        if exceeded.get() {
            ratio_exceeded(path)
        } else {
            error
        }
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn extract_tar(
    path: &Path,
    format: PackFormat,
    root: &Path,
    selected: Option<&[PathBuf]>,
    conflicts: &mut Conflicts,
    limits: Limits,
    ctx: &JobCtx,
    skipped: &mut Vec<Location>,
) -> Result<(u64, u64), VfsError> {
    let mut progress = (0_u64, 0_u64);
    let bytes = with_tar_stream(path, format, limits, |reader| {
        fs::create_dir_all(root).map_err(|error| io_error(root, error))?;
        decode_tar(
            path,
            reader,
            root,
            selected,
            conflicts,
            limits,
            ctx,
            &mut progress,
            skipped,
        )
    })?;
    Ok((progress.1, bytes))
}

/// The files and bytes an unpack of the `selected` members of a TAR archive
/// writes (a hard link as a copy of the file it names), refused when their
/// declared total exceeds the [`Limits`] of the archive's size.
pub(super) fn plan_tar(
    path: &Path,
    format: PackFormat,
    selected: Option<&[PathBuf]>,
    limits: Limits,
    ctx: &JobCtx,
) -> Result<Plan, VfsError> {
    let compressed_size = archive_len(path)?;
    with_tar_stream(path, format, limits, |reader| {
        let mut archive = tar::Archive::new(reader);
        let entries = archive
            .entries()
            .map_err(|error| invalid(path, error.to_string()))?
            .raw(true);
        let mut plan = Plan::default();
        let mut extensions = crate::tar_headers::Extensions::default();
        let mut names = MemberNames::native().replacing();
        // The selected regular files, which a hard link copies.
        let mut files = HashMap::<PathBuf, u64>::new();
        for entry in entries {
            if ctx.cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            let mut entry = entry.map_err(|error| invalid(path, error.to_string()))?;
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
            // Names that cannot be represented are skipped by the unpack.
            let Ok(placement) = names.place_tracked(&resolved.path, entry_type.is_dir()) else {
                continue;
            };
            let member = placement.path;
            if member.as_os_str().is_empty() || !selected_path(selected, &member) {
                continue;
            }
            let size = if entry_type.is_file() {
                let size = entry.size();
                files.insert(member, size);
                size
            } else if entry_type.is_hard_link() {
                let Some(size) = resolved
                    .link
                    .as_deref()
                    .and_then(|target| names.lookup(target))
                    .and_then(|target| files.get(&target).copied())
                else {
                    continue;
                };
                size
            } else {
                continue;
            };
            plan.files = plan.files.saturating_add(1);
            plan.bytes = plan.bytes.saturating_add(size);
            limits.check(path, plan.bytes, compressed_size)?;
        }
        Ok(plan)
    })
}

/// Fails for a sparse file whose map goes on in blocks behind its header
/// ([`has_sparse_blocks`]): copying the raw entries of its archive would lose
/// what comes after it.
pub(super) fn refuse_sparse_blocks(header: &tar::Header, archive: &Path) -> Result<(), VfsError> {
    if has_sparse_blocks(header) {
        return Err(invalid(
            archive,
            // Translators: why a TAR archive cannot be changed. A sparse file has long runs of zeros that are not stored.
            gettext("the archive holds a sparse file in many pieces, which is not supported"),
        ));
    }
    Ok(())
}

/// The members of a TAR archive (extension headers do not count) and their
/// sizes, and what the archive browser shows of them.
fn scan_tar<R: Read>(path: &Path, reader: R, ctx: &JobCtx) -> Result<(Plan, Members), VfsError> {
    let max_entries = ctx.registry.archives().config().max_entries;
    let mut archive = tar::Archive::new(reader);
    let entries = archive
        .entries()
        .map_err(|error| invalid(path, error.to_string()))?
        .raw(true);
    let mut plan = Plan::default();
    let mut members = Members::default();
    let mut extensions = crate::tar_headers::Extensions::default();
    let mut names = MemberNames::native().replacing();
    for (index, entry) in entries.enumerate() {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        if index >= max_entries {
            return Err(invalid(path, "archive entry limit exceeded"));
        }
        let mut entry = entry.map_err(|error| invalid(path, error.to_string()))?;
        if extensions
            .absorb(&mut entry)
            .map_err(|error| invalid(path, error.to_string()))?
        {
            continue;
        }
        let resolved = extensions
            .resolve(&entry)
            .map_err(|error| invalid(path, error.to_string()))?;
        refuse_sparse_blocks(entry.header(), path)?;
        plan.files = plan.files.saturating_add(1);
        plan.bytes = plan.bytes.saturating_add(entry.size());
        let header = entry.header();
        let kind = header.entry_type();
        // The file a hard link stands for, looked up before the link takes its
        // name; its size is the one shown.
        let linked = if kind.is_hard_link() {
            resolved
                .link
                .as_deref()
                .and_then(|target| names.lookup(target))
                .and_then(|target| members.get(&target))
                .filter(|member| member.regular)
                .and_then(|member| member.size)
        } else {
            None
        };
        let is_dir = kind.is_dir();
        // A member whose name cannot be shown is not in anyone's way.
        let Ok(placement) = names.place_tracked(&resolved.path, is_dir) else {
            continue;
        };
        let member = Existing {
            is_dir,
            size: (!is_dir).then(|| linked.unwrap_or_else(|| entry.size())),
            modified: header
                .mtime()
                .ok()
                .map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds)),
            regular: kind.is_file() || linked.is_some(),
            fixed: placement.changed,
            ..Existing::default()
        };
        members.insert(placement.path, member);
    }
    extensions
        .finish()
        .map_err(|error| invalid(path, error.to_string()))?;
    Ok((plan, members))
}

/// The members of the ZIP archive, from its directory only: encrypted members
/// need no password.
fn scan_zip(path: &Path, ctx: &JobCtx) -> Result<(Plan, Members), VfsError> {
    let file = File::open(path).map_err(|error| io_error(path, error))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|error| invalid(path, error.to_string()))?;
    let code_page = zip_code_page(ctx);
    let mut plan = Plan::default();
    let mut members = Members::default();
    let mut names = MemberNames::native();
    for index in 0..archive.len() {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let entry = archive
            .by_index_raw(index)
            .map_err(|error| invalid(path, error.to_string()))?;
        plan.files = plan.files.saturating_add(1);
        plan.bytes = plan.bytes.saturating_add(entry.size());
        let item = ZipItem::stored(&entry, code_page);
        let is_dir = item.names_dir();
        // A member whose name cannot be shown is not in anyone's way.
        let Ok(placement) = names.place_tracked(&item.name, is_dir) else {
            continue;
        };
        let member = Existing {
            is_dir,
            size: (!is_dir).then_some(item.size),
            modified: item.modified,
            regular: !is_dir && !entry.is_symlink(),
            ..Existing::default()
        };
        members.insert(placement.path, member);
    }
    Ok((plan, members))
}

/// Reads the ZIP or TAR archive `path` once: how many members it has, their
/// size, and what is where in it.
pub(super) fn scan_archive(
    path: &Path,
    format: PackFormat,
    ctx: &JobCtx,
) -> Result<(Plan, Members), VfsError> {
    if format == PackFormat::Zip {
        return scan_zip(path, ctx);
    }
    let file = File::open(path).map_err(|error| io_error(path, error))?;
    scan_tar(path, tar_stream(path, format, Box::new(file))?, ctx)
}
