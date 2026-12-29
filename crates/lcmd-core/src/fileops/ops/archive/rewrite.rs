use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::i18n::gettext;
use crate::jobs::FailureText;
use crate::jobs::{JobCtx, JobError, JobKind, Operation, Outcome, Plan};
use crate::policy::FsOperation;
use crate::{EntryKind, Location, VfsError};

use super::additions::{self, Additions};
use super::detect::detect_format;
use super::external::{advance_file, copy_cancellable};
use super::names::{
    Backslashes, checked_name, invalid, io_error, safe_member, shown_member, zip_stored_name,
};
use super::pack::{
    ProgressReader, ZIP64_MEMBER, archive_file, commit_temp, pack_plan, partial_file, refreshed,
    refuse_disc_write, refuse_rar_write, refuse_volume_write, tar_entry, walk_sources,
};
use super::plugin_write;
use super::tar_extract::{finish_stream, refuse_sparse_blocks, scan_archive, tar_stream};
use super::time::zip_timestamp;
use super::unpack::CancellableFile;
use super::zip_extract::{ZipItem, with_utc_mtime};
use super::{AddToArchive, DeleteFromZip, PackFormat, SourceItem, allowed, zip_code_page};
use crate::vfs::archive::member_names::MemberNames;

/// Rebuilds the ZIP archive `archive_path` into `temporary` without the
/// members at or under the paths `excluded` (as the archive browser shows
/// them) and with `additions` (under `directory`), which replace members of
/// the same path (only those: what is in a folder of that path stays).
///
/// Members that stay are copied as stored (`raw_copy_file`): their
/// compressed and encrypted data, their name bytes and UTF-8 flag (a name in
/// a DOS code page keeps its code page), times, modes and extra fields. Only
/// a member named by an Info-ZIP Unicode Path field (0x7075) is written under
/// that UTF-8 name with the UTF-8 flag, the same name it is shown with. New
/// members get UTF-8 names ([`zip_stored_name`]), with the UTF-8 flag when they
/// are not ASCII.
/// Members are matched to `excluded` by the names the browser shows
/// ([`zip_member_name`], [`MemberNames`]), so the same code page is used.
pub(super) fn existing_zip_to_temp(
    archive_path: &Path,
    temporary: &tempfile::NamedTempFile,
    excluded: &[PathBuf],
    additions: &[SourceItem],
    directory: &Path,
    ctx: &JobCtx,
) -> Result<(), VfsError> {
    let input = CancellableFile {
        file: File::open(archive_path).map_err(|error| io_error(archive_path, error))?,
        cancel: &ctx.cancel,
    };
    let mut archive =
        zip::ZipArchive::new(input).map_err(|error| invalid(archive_path, error.to_string()))?;
    let output = temporary
        .reopen()
        .map_err(|error| io_error(temporary.path(), error))?;
    let mut writer = zip::ZipWriter::new(output);
    let mut replacements = HashSet::new();
    for item in additions {
        let name = checked_name(&directory.join(&item.name))?;
        if !replacements.insert(safe_member(&name)?) {
            return Err(invalid(
                archive_path,
                "sources map to duplicate archive paths",
            ));
        }
    }
    let code_page = zip_code_page(ctx);
    let mut names = MemberNames::native();
    for index in 0..archive.len() {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        let entry = archive
            .by_index_raw(index)
            .map_err(|error| invalid(archive_path, error.to_string()))?;
        let item = ZipItem::stored(&entry, code_page);
        // A member whose name cannot be shown is not listed, so it cannot be
        // excluded: it stays as it is.
        if let Ok(placement) = names.place_tracked(&item.name, item.names_dir()) {
            let member = placement.path;
            if !member.as_os_str().is_empty()
                && (excluded.iter().any(|path| member.starts_with(path))
                    || replacements.contains(&member))
            {
                // Left out, or replaced by an addition: dealt with.
                advance_file(ctx, archive_path);
                continue;
            }
        }
        writer.raw_copy_file(entry).map_err(|error| {
            if ctx.cancel.is_cancelled() {
                VfsError::Cancelled
            } else {
                invalid(archive_path, error.to_string())
            }
        })?;
        let mut progress = ctx.progress();
        progress.bytes_done = progress.bytes_done.saturating_add(item.size);
        ctx.set_progress(progress);
        advance_file(ctx, archive_path);
    }
    for item in additions {
        let name = checked_name(&directory.join(&item.name))?;
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let mut archive_name = zip_stored_name(name);
        let is_dir = matches!(item.kind, EntryKind::Dir);
        if is_dir && !archive_name.ends_with('/') {
            archive_name.push('/');
        }
        let mode = match item.kind {
            EntryKind::Symlink { .. } => (item.mode & 0o7777) | 0o120_000,
            _ => item.mode,
        };
        let options = zip::write::SimpleFileOptions::default()
            .last_modified_time(zip_timestamp(item.modified))
            .unix_permissions(mode)
            .large_file(item.size >= ZIP64_MEMBER);
        let options = with_utc_mtime(options, item.modified)
            .map_err(|error| invalid(archive_path, error.to_string()))?;
        if is_dir {
            writer
                .add_directory(archive_name, options)
                .map_err(|error| invalid(archive_path, error.to_string()))?;
            advance_file(ctx, &item.path);
        } else if let EntryKind::Symlink { target, .. } = &item.kind {
            writer
                .add_symlink(archive_name, target.to_string_lossy(), options)
                .map_err(|error| invalid(archive_path, error.to_string()))?;
            advance_file(ctx, &item.path);
        } else {
            writer
                .start_file(archive_name, options)
                .map_err(|error| invalid(archive_path, error.to_string()))?;
            match &item.kind {
                EntryKind::File => {
                    let mut input =
                        File::open(&item.path).map_err(|error| io_error(&item.path, error))?;
                    copy_cancellable(&mut input, &mut writer, &item.path, ctx)?;
                    advance_file(ctx, &item.path);
                }
                EntryKind::Dir | EntryKind::Symlink { .. } | EntryKind::Special => {}
            }
        }
    }
    let output = writer
        .finish()
        .map_err(|error| invalid(archive_path, error.to_string()))?;
    output
        .sync_all()
        .map_err(|error| io_error(temporary.path(), error))?;
    Ok(())
}

/// Copies the TAR stream `input` to `output` without the members at or under
/// the paths `excluded` (as the archive browser shows them; every copy of a
/// member stored more than once), then appends `additions` (under `directory`).
///
/// An addition does not remove a member of the same name: the last copy is the
/// one shown and extracted, and hard links stored before it keep the content of
/// the earlier one. A hard link to an `excluded` member is copied as it is and
/// would lead to nothing (no caller excludes members yet).
///
/// `input` is read to its end, so a damaged or cut compressed stream fails.
/// What it holds after the end marker of the archive is not kept: nothing shows
/// it.
#[allow(clippy::too_many_arguments)]
pub(super) fn rewrite_tar_body<R: Read, W: Write>(
    input: R,
    output: W,
    archive_path: &Path,
    excluded: &[PathBuf],
    additions: &[SourceItem],
    directory: &Path,
    ctx: &JobCtx,
    changed: &mut Vec<JobError>,
) -> Result<W, VfsError> {
    let mut archive = tar::Archive::new(input);
    let mut builder = tar::Builder::new(output);
    builder.follow_symlinks(false);
    let entries = archive
        .entries()
        .map_err(|error| invalid(archive_path, error.to_string()))?
        .raw(true);
    let initial = ctx.progress();
    let mut progress = (initial.bytes_done, initial.files_done);
    let mut extensions = crate::tar_headers::Extensions::default();
    // The names the browser shows, which `excluded` holds.
    let mut names = MemberNames::native().replacing();
    for result in entries {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        let mut entry = result.map_err(|error| invalid(archive_path, error.to_string()))?;
        if extensions
            .absorb(&mut entry)
            .map_err(|error| invalid(archive_path, error.to_string()))?
        {
            continue;
        }
        let resolved = extensions
            .resolve(&entry)
            .map_err(|error| invalid(archive_path, error.to_string()))?;
        refuse_sparse_blocks(entry.header(), archive_path)?;
        // Members stay whatever their names are, the folder of the archive
        // itself (`./`) and names that are not shown as well: nothing is
        // written under them here.
        let is_dir = entry.header().entry_type().is_dir();
        let keep = !names
            .place_tracked(&resolved.path, is_dir)
            .is_ok_and(|placement| excluded.iter().any(|path| placement.path.starts_with(path)));
        // A member's long-name and PAX headers go (or stay) with it; global
        // headers belong to the whole archive and are always kept.
        for raw in resolved.headers {
            if keep || raw.global {
                builder
                    .append(&raw.header, raw.data.as_slice())
                    .map_err(|error| io_error(archive_path, error))?;
            }
        }
        if !keep {
            advance_file(ctx, archive_path);
            let current = ctx.progress();
            progress = (current.bytes_done, current.files_done);
            continue;
        }
        let header = entry.header().clone();
        {
            let mut reader = ProgressReader {
                reader: &mut entry,
                ctx,
                total: initial.bytes_total,
                item_count: initial.files_total,
                progress: &mut progress,
                current: archive_path,
            };
            builder
                .append(&header, &mut reader)
                .map_err(|error| io_error(archive_path, error))?;
        }
        advance_file(ctx, archive_path);
        let current = ctx.progress();
        progress = (current.bytes_done, current.files_done);
    }
    extensions
        .finish()
        .map_err(|error| invalid(archive_path, error.to_string()))?;
    finish_stream(archive.into_inner(), archive_path, ctx)?;
    for item in additions {
        let mut item = item.clone();
        item.name = checked_name(&directory.join(item.name))?;
        tar_entry(
            &mut builder,
            &item,
            ctx,
            initial.bytes_total,
            initial.files_total,
            &mut progress,
            None,
            changed,
        )?;
    }
    builder
        .into_inner()
        .map_err(|error| VfsError::from_io(&"temporary tar archive", error))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn rewrite_tar_to_temp(
    archive_path: &Path,
    temporary: &tempfile::NamedTempFile,
    format: PackFormat,
    excluded: &[PathBuf],
    additions: &[SourceItem],
    directory: &Path,
    ctx: &JobCtx,
    changed: &mut Vec<JobError>,
) -> Result<(), VfsError> {
    let file = File::open(archive_path).map_err(|error| io_error(archive_path, error))?;
    let output = temporary
        .reopen()
        .map_err(|error| io_error(temporary.path(), error))?;
    let input = tar_stream(archive_path, format, Box::new(file))?;
    let output = match format {
        PackFormat::Tar => {
            let file = rewrite_tar_body(
                input,
                output,
                archive_path,
                excluded,
                additions,
                directory,
                ctx,
                changed,
            )?;
            file.sync_all()
                .map_err(|error| io_error(temporary.path(), error))?;
            return Ok(());
        }
        PackFormat::TarGz => {
            let encoder = flate2::write::GzEncoder::new(output, flate2::Compression::default());
            rewrite_tar_body(
                input,
                encoder,
                archive_path,
                excluded,
                additions,
                directory,
                ctx,
                changed,
            )?
            .finish()
            .map_err(|error| io_error(temporary.path(), error))?
        }
        PackFormat::TarBz2 => {
            let encoder = bzip2::write::BzEncoder::new(output, bzip2::Compression::new(9));
            rewrite_tar_body(
                input,
                encoder,
                archive_path,
                excluded,
                additions,
                directory,
                ctx,
                changed,
            )?
            .finish()
            .map_err(|error| io_error(temporary.path(), error))?
        }
        PackFormat::TarXz => {
            let encoder = liblzma::write::XzEncoder::new(output, 6);
            rewrite_tar_body(
                input,
                encoder,
                archive_path,
                excluded,
                additions,
                directory,
                ctx,
                changed,
            )?
            .finish()
            .map_err(|error| io_error(temporary.path(), error))?
        }
        PackFormat::TarZst => {
            let encoder = zstd::stream::write::Encoder::new(output, 3)
                .map_err(|error| io_error(temporary.path(), error))?;
            rewrite_tar_body(
                input,
                encoder,
                archive_path,
                excluded,
                additions,
                directory,
                ctx,
                changed,
            )?
            .finish()
            .map_err(|error| io_error(temporary.path(), error))?
        }
        // Refused by `tar_stream`.
        PackFormat::SevenZip | PackFormat::Rar | PackFormat::Zip => {
            return Err(invalid(archive_path, "not a tar archive"));
        }
    };
    output
        .sync_all()
        .map_err(|error| io_error(temporary.path(), error))
}

/// Tells whether another program wrote the archive between two looks at it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    fn of(file: &File, archive: &Path) -> Result<Self, VfsError> {
        let metadata = file.metadata().map_err(|error| io_error(archive, error))?;
        Ok(Self {
            size: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }

    /// The stamp of the file at `archive` now.
    fn at(archive: &Path) -> Result<Self, VfsError> {
        let file = File::open(archive).map_err(|error| io_error(archive, error))?;
        Self::of(&file, archive)
    }

    /// Fails with `message` when the file at `archive` is not as it was.
    fn still(self, archive: &Path, message: String) -> Result<(), VfsError> {
        if Self::at(archive)? == self {
            Ok(())
        } else {
            Err(invalid(archive, message))
        }
    }
}

fn changed_while_adding() -> String {
    // Translators: why adding files to an archive failed: another program wrote the archive after lcmd had read its contents.
    gettext("the archive was changed by another program; nothing was added")
}

/// What [`AddToArchive`] decided in its plan, for its run.
#[derive(Clone, Debug)]
pub(super) struct PlannedAddition {
    /// The archive that was read.
    stamp: Stamp,
    additions: Additions,
    /// A plugin writes the archive.
    plugin: bool,
}

impl Operation for AddToArchive {
    fn kind(&self) -> JobKind {
        JobKind::Pack
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(&self.sources, Some(Location::local(&self.archive)))
    }

    fn locations(&self) -> Option<Vec<Location>> {
        Some(
            self.sources
                .iter()
                .cloned()
                .chain([Location::local(&self.archive)])
                .collect(),
        )
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        allowed(
            ctx,
            FsOperation::UpdateArchive,
            &[Location::local(&self.archive)],
            None,
        )?;
        allowed(ctx, FsOperation::Pack, &self.sources, None)?;
        if plugin_write::is_plugin_archive(&self.archive, ctx)? {
            let file = File::open(&self.archive).map_err(|error| io_error(&self.archive, error))?;
            let stamp = Stamp::of(&file, &self.archive)?;
            drop(file);
            let additions = plugin_write::plan_additions(self, ctx)?;
            let plan = pack_plan(&additions.items);
            self.planned = Some(PlannedAddition {
                stamp,
                additions,
                plugin: true,
            });
            return Ok(plan);
        }
        let mut refused = Vec::new();
        let sources = walk_sources(&self.sources, ctx, Backslashes::Kept, &mut refused)?;
        refuse_disc_write(&self.archive)?;
        refuse_volume_write(&self.archive)?;
        let mut file = File::open(&self.archive).map_err(|error| io_error(&self.archive, error))?;
        let format = detect_format(&self.archive, &mut file)?;
        refuse_rar_write(&self.archive, format)?;
        let stamp = Stamp::of(&file, &self.archive)?;
        drop(file);
        let (existing, members) = scan_archive(&self.archive, format, ctx)?;
        // Every question is asked here, before anything is written.
        let mut additions = additions::place(
            sources,
            &self.directory,
            &self.archive,
            members,
            self.conflict_policy,
            ctx,
        )?;
        additions.errors.splice(..0, refused);
        let added = pack_plan(&additions.items);
        let plan = if additions.items.is_empty() {
            Plan::default()
        } else {
            Plan {
                files: existing.files.saturating_add(added.files),
                bytes: existing.bytes.saturating_add(added.bytes),
            }
        };
        self.planned = Some(PlannedAddition {
            stamp,
            additions,
            plugin: false,
        });
        Ok(plan)
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let Some(PlannedAddition {
            stamp,
            additions,
            plugin,
        }) = self.planned.take()
        else {
            return Outcome::Failed("the job was not planned".to_owned().into());
        };
        let Additions {
            items,
            skipped,
            mut errors,
        } = additions;
        if items.is_empty() {
            // Nothing to add: the archive is not rewritten.
            return Outcome::from_results(errors, skipped);
        }
        let mut changed = Vec::new();
        let result = (|| {
            if !plugin {
                refuse_disc_write(&self.archive)?;
                refuse_volume_write(&self.archive)?;
            }
            // Closed before the rebuilt archive replaces it: Windows refuses to
            // replace a file that is still open.
            let format = {
                let mut input =
                    File::open(&self.archive).map_err(|error| io_error(&self.archive, error))?;
                // The answers are about the members it had.
                if Stamp::of(&input, &self.archive)? != stamp {
                    return Err(invalid(&self.archive, changed_while_adding()));
                }
                if plugin {
                    None
                } else {
                    Some(detect_format(&self.archive, &mut input)?)
                }
            };
            let additions = refreshed(items)?;
            let Some(format) = format else {
                return plugin_write::add(&self.archive, &additions, ctx);
            };
            refuse_rar_write(&self.archive, format)?;
            // The names of the additions are complete.
            let directory = Path::new("");
            let target = archive_file(&self.archive)?;
            let parent = target.parent().unwrap_or_else(|| Path::new("."));
            let temporary = partial_file(parent).map_err(|error| io_error(parent, error))?;
            if format == PackFormat::Zip {
                existing_zip_to_temp(&self.archive, &temporary, &[], &additions, directory, ctx)?;
            } else {
                rewrite_tar_to_temp(
                    &self.archive,
                    &temporary,
                    format,
                    &[],
                    &additions,
                    directory,
                    ctx,
                    &mut changed,
                )?;
            }
            commit_temp(temporary, &target, ctx, || {
                stamp.still(&self.archive, changed_while_adding())
            })
        })();
        errors.append(&mut changed);
        match result {
            Ok(()) => Outcome::from_results(errors, skipped),
            Err(VfsError::Cancelled) => Outcome::Cancelled,
            Err(error) => Outcome::Failed(FailureText::of(&error)),
        }
    }
}

impl Operation for DeleteFromZip {
    fn kind(&self) -> JobKind {
        JobKind::Delete {
            mode: crate::jobs::DeleteMode::Permanent,
        }
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(&[Location::local(&self.archive)], None)
    }

    fn locations(&self) -> Option<Vec<Location>> {
        Some(vec![Location::local(&self.archive)])
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        if self.members.is_empty() {
            return Err(invalid(&self.archive, "no archive entries selected"));
        }
        allowed(
            ctx,
            FsOperation::UpdateArchive,
            &[Location::local(&self.archive)],
            None,
        )?;
        if plugin_write::is_plugin_archive(&self.archive, ctx)? {
            return plugin_write::plan_deletion(self, ctx);
        }
        for member in &self.members {
            shown_member(member, &self.archive)?;
        }
        refuse_disc_write(&self.archive)?;
        refuse_volume_write(&self.archive)?;
        let mut file = File::open(&self.archive).map_err(|error| io_error(&self.archive, error))?;
        let format = detect_format(&self.archive, &mut file)?;
        refuse_rar_write(&self.archive, format)?;
        if format != PackFormat::Zip {
            return Err(invalid(
                &self.archive,
                "deleting entries is supported for ZIP only",
            ));
        }
        Ok(scan_archive(&self.archive, format, ctx)?.0)
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let result = (|| {
            if plugin_write::is_plugin_archive(&self.archive, ctx)? {
                return plugin_write::delete(self, ctx);
            }
            refuse_disc_write(&self.archive)?;
            refuse_volume_write(&self.archive)?;
            // Closed before the rebuilt archive replaces it: Windows refuses to
            // replace a file that is still open.
            let format = {
                let mut input =
                    File::open(&self.archive).map_err(|error| io_error(&self.archive, error))?;
                detect_format(&self.archive, &mut input)?
            };
            refuse_rar_write(&self.archive, format)?;
            if format != PackFormat::Zip {
                return Err(invalid(
                    &self.archive,
                    "deleting entries is supported for ZIP only",
                ));
            }
            let stamp = Stamp::at(&self.archive)?;
            let target = archive_file(&self.archive)?;
            let parent = target.parent().unwrap_or_else(|| Path::new("."));
            let temporary = partial_file(parent).map_err(|error| io_error(parent, error))?;
            existing_zip_to_temp(
                &self.archive,
                &temporary,
                &self.members,
                &[],
                Path::new(""),
                ctx,
            )?;
            commit_temp(temporary, &target, ctx, || {
                stamp.still(
                    &self.archive,
                    // Translators: why deleting from an archive failed: another program wrote the archive while lcmd was rewriting it.
                    gettext("the archive was changed by another program; nothing was deleted"),
                )
            })
        })();
        match result {
            Ok(()) => Outcome::Ok,
            Err(VfsError::Cancelled) => Outcome::Cancelled,
            Err(error) => Outcome::Failed(FailureText::of(&error)),
        }
    }
}
