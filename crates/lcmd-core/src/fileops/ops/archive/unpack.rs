use std::fs::File;
use std::io::{self, Read, Seek};
use std::path::Path;
use std::process::Command;

use crate::jobs::FailureText;
use crate::jobs::{ConflictPolicy, JobCtx, JobKind, Operation, Outcome, Plan};
use crate::ops::owner;
use crate::policy::FsOperation;
use crate::{Location, VfsError};

use super::conflicts::{Conflicts, Folding};
use super::detect::{open_archive_input, read_source};
use super::disc::ImageKind;
use super::external::{
    code_page_switches, external_entries, extract_external, rar_entries, remembered_password,
    run_archive_tool, run_external, seven_zip_command, seven_zip_tool_command,
    test_seven_zip_arguments, test_unrar_arguments,
};
use super::folders::OwnFolder;
use super::left_out::LinksLeftOut;
use super::limits::{COPY_BUFFER, Limits, ensure_free_space};
use super::names::{invalid, io_error, selected_path};
use super::tar_extract::{extract_tar, plan_tar};
use super::zip_extract::{extract_zip, read_zip_member, zip_item};
use super::{
    PackFormat, TestArchive, Unpack, allowed, browsed, disc, elevated, fat_image, zip_code_page,
};
use crate::vfs::archive::member_names::MemberNames;

/// Whether the jobs read `archive` through the browser: an e-mail message, a mailbox, and
/// what a plugin reads.
fn read_by_browser(archive: &Path, ctx: &JobCtx) -> Result<bool, VfsError> {
    if crate::vfs::archive::is_message_file(archive)
        || crate::vfs::archive::is_mailbox_file(archive)
    {
        return Ok(true);
    }
    let archives = ctx.registry.archives();
    archives.is_plugin_archive(&Location::local(archive), &ctx.cancel)
}

impl Unpack {
    /// The files and bytes the unpack writes, as the archive declares them,
    /// checked against the [`Limits`] (7z, RAR and UDF images declare theirs
    /// when they are unpacked).
    fn declared(&self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        if read_by_browser(&self.archive, ctx)? {
            let plan = browsed::plan(&self.archive, self.selected.as_deref(), ctx)?;
            let (_, archive_size) = open_archive_input(&self.archive)?;
            self.limits.check(&self.archive, plan.bytes, archive_size)?;
            return Ok(plan);
        }
        match disc::disc_kind(&self.archive) {
            Some(ImageKind::Iso9660) => {
                return disc::plan_iso(&self.archive, self.selected.as_deref(), ctx);
            }
            Some(ImageKind::Udf) => return Ok(Plan::default()),
            Some(ImageKind::Cd) => {
                return browsed::plan(&self.archive, self.selected.as_deref(), ctx);
            }
            Some(kind @ (ImageKind::Fat | ImageKind::Disk(_) | ImageKind::SquashFs)) => {
                return fat_image::plan_fat(&self.archive, kind, self.selected.as_deref(), ctx);
            }
            None => {}
        }
        let (archive, format) = read_source(&self.archive)?;
        match format {
            PackFormat::Zip => {
                let (file, archive_size) = open_archive_input(&archive)?;
                let mut zip = zip::ZipArchive::new(file)
                    .map_err(|error| invalid(&archive, error.to_string()))?;
                let mut plan = Plan::default();
                let mut names = MemberNames::native();
                let code_page = zip_code_page(ctx);
                for index in 0..zip.len() {
                    if ctx.cancel.is_cancelled() {
                        return Err(VfsError::Cancelled);
                    }
                    // Metadata only: encrypted members are planned without their password.
                    let item = zip_item(&mut zip, index, &archive, code_page)?;
                    let Ok(placement) = names.place_tracked(&item.name, item.names_dir()) else {
                        continue;
                    };
                    let member = placement.path;
                    if !member.as_os_str().is_empty()
                        && selected_path(self.selected.as_deref(), &member)
                        && !item.is_dir
                    {
                        plan.files += 1;
                        plan.bytes = plan.bytes.saturating_add(item.size);
                    }
                }
                self.limits.check(&archive, plan.bytes, archive_size)?;
                Ok(plan)
            }
            PackFormat::Tar
            | PackFormat::TarGz
            | PackFormat::TarBz2
            | PackFormat::TarXz
            | PackFormat::TarZst => {
                plan_tar(&archive, format, self.selected.as_deref(), self.limits, ctx)
            }
            PackFormat::SevenZip | PackFormat::Rar => Ok(Plan::default()),
        }
    }
}

impl Operation for Unpack {
    fn kind(&self) -> JobKind {
        JobKind::Unpack
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(
            &[Location::local(&self.archive)],
            Some(Location::local(&self.target)),
        )
    }

    fn batch(&self) -> Option<crate::jobs::JobBatch> {
        self.batch.clone()
    }

    fn locations(&self) -> Option<Vec<Location>> {
        Some(vec![
            Location::local(&self.archive),
            Location::local(&self.target),
        ])
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        // The target folder may not exist yet; the mount that would hold it decides.
        allowed(
            ctx,
            FsOperation::Unpack,
            &[Location::local(&self.archive)],
            Some(&self.target),
        )?;
        if !self.in_staging && elevated::needs_staging(ctx, &[&self.archive, &self.target]) {
            let staging = elevated::Staging::new()?;
            let mut staged = self.staged(&staging)?;
            let archive = Location::local(&self.archive);
            let vfs = ctx.registry.resolve(&archive);
            elevated::download(vfs.as_ref(), &archive, &staged.archive, ctx)?;
            let plan = staged.plan(ctx)?;
            self.owners = owner::decide_for_archive(
                ctx,
                &staged.archive,
                &Location::local(&self.target),
                |member| selected_path(self.selected.as_deref(), member),
            )?;
            self.staging = Some(std::sync::Arc::new(staging));
            return Ok(plan);
        }
        let plan = self.declared(ctx)?;
        // Nothing is written when the target's volume has no room for what the
        // archive declares (7z, RAR and UDF images: when they are listed).
        ensure_free_space(ctx, &self.target, plan.bytes)?;
        Ok(plan)
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let own = match self
            .own_folder
            .then(|| OwnFolder::prepare(&ctx.registry, &self.target))
            .transpose()
        {
            Ok(own) => own,
            Err(error) => return Outcome::Failed(FailureText::of(&error)),
        };
        let outcome = self.unpack(ctx);
        if let Some(own) = own
            && !matches!(outcome, Outcome::Ok)
        {
            own.remove_if_empty(&ctx.registry);
        }
        outcome
    }
}

impl Unpack {
    /// Writes the archive into the target.
    fn unpack(&mut self, ctx: &mut JobCtx) -> Outcome {
        if self.conflict_policy == ConflictPolicy::SkipSame {
            ctx.skip_same_files();
        }
        if let Some(staging) = self.staging.clone() {
            // Unpacked in the staging folder, then copied into the target through
            // the elevation helper, asking about conflicts there.
            let mut staged = match self.staged(&staging) {
                Ok(staged) => staged,
                Err(error) => return Outcome::Failed(FailureText::of(&error)),
            };
            let unpacked = staged.run(ctx).with_links_of(
                &Location::local(&staged.archive),
                &Location::local(&self.archive),
            );
            if !matches!(unpacked, Outcome::Ok | Outcome::Partial { .. }) {
                return unpacked;
            }
            ctx.staged = Some(crate::jobs::Staged {
                folder: staged.target.clone(),
                archive: Location::local(&self.archive),
                undated: std::mem::take(&mut staged.undated),
                owners: std::mem::take(&mut self.owners),
            });
            let copied = elevated::upload(&staged.target, &self.target, self.conflict_policy, ctx);
            ctx.staged = None;
            // Named where they are to be, as without the staging folder.
            return elevated::combine(unpacked, copied)
                .with_locations_of(&staged.target, &self.target)
                .with_locations_of(&staged.archive, &self.archive);
        }
        let mut skipped = Vec::new();
        let mut conflicts = Conflicts::new(self.conflict_policy, self.folding);
        // Not into the staging folder of the elevated mode, whose paths are not
        // the user's.
        if !self.in_staging {
            conflicts.ask_about_writes(&self.target);
        }
        let result = (|| {
            if read_by_browser(&self.archive, ctx)? {
                return browsed::extract(
                    &self.archive,
                    &self.target,
                    self.selected.as_deref(),
                    &mut conflicts,
                    ctx,
                    &mut skipped,
                );
            }
            match disc::disc_kind(&self.archive) {
                Some(kind @ (ImageKind::Fat | ImageKind::Disk(_) | ImageKind::SquashFs)) => {
                    return fat_image::extract_fat(
                        &self.archive,
                        kind,
                        &self.target,
                        self.selected.as_deref(),
                        &mut conflicts,
                        ctx,
                        &mut skipped,
                    );
                }
                Some(ImageKind::Cd) => {
                    return browsed::extract(
                        &self.archive,
                        &self.target,
                        self.selected.as_deref(),
                        &mut conflicts,
                        ctx,
                        &mut skipped,
                    );
                }
                Some(ImageKind::Iso9660) => {
                    return disc::extract_iso(
                        &self.archive,
                        &self.target,
                        self.selected.as_deref(),
                        &mut conflicts,
                        ctx,
                        &mut skipped,
                    );
                }
                Some(ImageKind::Udf) => {
                    disc::require_seven_zip(&self.archive, ctx)?;
                    return extract_external(
                        &self.archive,
                        PackFormat::SevenZip,
                        &self.target,
                        self.selected.as_deref(),
                        &mut conflicts,
                        self.limits,
                        ctx,
                        &mut skipped,
                    );
                }
                None => {}
            }
            let (archive, format) = read_source(&self.archive)?;
            match format {
                PackFormat::SevenZip => {
                    if !ctx.platform.capabilities().seven_zip {
                        return Err(invalid(&self.archive, "7z was not found on PATH"));
                    }
                    return extract_external(
                        &archive,
                        format,
                        &self.target,
                        self.selected.as_deref(),
                        &mut conflicts,
                        self.limits,
                        ctx,
                        &mut skipped,
                    );
                }
                PackFormat::Rar => {
                    return extract_external(
                        &archive,
                        format,
                        &self.target,
                        self.selected.as_deref(),
                        &mut conflicts,
                        self.limits,
                        ctx,
                        &mut skipped,
                    );
                }
                _ => {}
            }
            if format == PackFormat::Zip {
                let (files, bytes) = extract_zip(
                    &archive,
                    &self.target,
                    self.selected.as_deref(),
                    &mut conflicts,
                    self.limits,
                    ctx,
                    &mut skipped,
                )?;
                Ok((files, bytes))
            } else {
                extract_tar(
                    &archive,
                    format,
                    &self.target,
                    self.selected.as_deref(),
                    &mut conflicts,
                    self.limits,
                    ctx,
                    &mut skipped,
                )
            }
        })();
        self.undated = std::mem::take(&mut conflicts.undated);
        match result {
            Ok(_) => {
                // Every member is dealt with, the ones left out too.
                ctx.items_done(ctx.progress().files_total);
                ctx.publish_progress();
                Outcome::from_results(conflicts.errors, skipped)
                    .with_links(conflicts.links.finish(&self.archive))
            }
            Err(VfsError::Cancelled) => Outcome::Cancelled,
            Err(error) => Outcome::Failed(FailureText::of(&error)),
        }
    }
}

impl Operation for TestArchive {
    fn kind(&self) -> JobKind {
        JobKind::TestArchive
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(&[Location::local(&self.archive)], None)
    }

    fn locations(&self) -> Option<Vec<Location>> {
        Some(vec![Location::local(&self.archive)])
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        allowed(
            ctx,
            FsOperation::TestArchive,
            &[Location::local(&self.archive)],
            None,
        )?;
        Ok(Plan::default())
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        // Entries of a disk image that an unpack would skip (`test_fat`), and
        // the sparse files of a TAR archive, which cannot be read.
        let mut skipped = Vec::new();
        let mut links = LinksLeftOut::default();
        let result = (|| {
            if read_by_browser(&self.archive, ctx)? {
                return browsed::test(&self.archive, ctx);
            }
            match disc::disc_kind(&self.archive) {
                Some(ImageKind::Iso9660) => return disc::test_iso(&self.archive, ctx),
                Some(ImageKind::Cd) => return browsed::test(&self.archive, ctx),
                Some(kind @ (ImageKind::Fat | ImageKind::Disk(_) | ImageKind::SquashFs)) => {
                    return fat_image::test_fat(&self.archive, kind, ctx, &mut skipped, &mut links);
                }
                Some(ImageKind::Udf) => {
                    disc::require_seven_zip(&self.archive, ctx)?;
                    ctx.set_progress(crate::JobProgress {
                        files_total: 1,
                        current: Some(Location::local(&self.archive)),
                        ..crate::JobProgress::default()
                    });
                    return run_external(
                        "7z",
                        &test_seven_zip_arguments(&self.archive),
                        &self.archive,
                        ctx,
                    );
                }
                None => {}
            }
            let (archive, format) = read_source(&self.archive)?;
            match format {
                PackFormat::SevenZip => {
                    if !ctx.platform.capabilities().seven_zip {
                        return Err(invalid(&self.archive, "7z was not found on PATH"));
                    }
                    return ctx.with_archive_password(|| test_seven_zip(&archive, ctx));
                }
                PackFormat::Rar => {
                    return ctx.with_archive_password(|| test_rar(&archive, ctx));
                }
                _ => {}
            }
            if format == PackFormat::Zip {
                let (file, _) = open_archive_input(&archive)?;
                let mut zip = zip::ZipArchive::new(file)
                    .map_err(|error| invalid(&archive, error.to_string()))?;
                let count = zip.len();
                let code_page = zip_code_page(ctx);
                let mut done = 0_u64;
                for index in 0..count {
                    if ctx.cancel.is_cancelled() {
                        return Err(VfsError::Cancelled);
                    }
                    ctx.wait_if_paused();
                    let encrypted = zip_item(&mut zip, index, &archive, code_page)?.encrypted;
                    let archive = &archive;
                    // A wrong password repeats the member (`read_zip_member`), so the
                    // bytes count from where the member started.
                    let start = done;
                    done = read_zip_member(&mut zip, index, encrypted, archive, ctx, |entry| {
                        let mut read_total = start;
                        let mut buffer = vec![0_u8; COPY_BUFFER];
                        loop {
                            let read = entry.read(&mut buffer).map_err(|error| {
                                if encrypted {
                                    io_error(archive, error)
                                } else {
                                    invalid(archive, error.to_string())
                                }
                            })?;
                            if read == 0 {
                                break;
                            }
                            read_total = read_total.saturating_add(read as u64);
                            ctx.set_progress(crate::JobProgress {
                                files_done: index as u64,
                                files_total: count as u64,
                                bytes_done: read_total,
                                current: Some(Location::local(archive)),
                                ..crate::JobProgress::default()
                            });
                        }
                        Ok(read_total)
                    })?;
                }
            } else {
                let root = lcmd_vfs::temp::staging("lcmd-test-")
                    .map_err(|error| io_error(&archive, error))?;
                // Names that meet in the scratch folder are no fault.
                let mut conflicts = Conflicts::new(ConflictPolicy::Overwrite, Folding::Real);
                let mut not_unpacked = Vec::new();
                extract_tar(
                    &archive,
                    format,
                    root.path(),
                    None,
                    &mut conflicts,
                    Limits::DEFAULT,
                    ctx,
                    &mut not_unpacked,
                )?;
                // One that a later member of its name replaces is not missed.
                skipped = not_unpacked
                    .iter()
                    .filter_map(|location| match location {
                        Location::Local(path) => Some(path),
                        _ => None,
                    })
                    .filter(|target| conflicts.sparse.contains(*target))
                    .filter_map(|target| target.strip_prefix(root.path()).ok())
                    .map(|member| fat_image::skipped_location(&self.archive, member))
                    .collect();
            }
            Ok::<(), VfsError>(())
        })();
        match result {
            Ok(()) => {
                Outcome::from_results(Vec::new(), skipped).with_links(links.finish(&self.archive))
            }
            Err(VfsError::Cancelled) => Outcome::Cancelled,
            Err(error) => Outcome::Failed(FailureText::of(&error)),
        }
    }
}

/// Tests a 7z archive with `7z t` (with the remembered password, if any).
pub(super) fn test_seven_zip(archive: &Path, ctx: &JobCtx) -> Result<(), VfsError> {
    let password = remembered_password(archive, ctx);
    let scratch = lcmd_vfs::temp::dir("lcmd-test-")
        .map_err(|error| io_error(archive, io::Error::other(error.to_string())))?;
    let entries = external_entries(
        archive,
        scratch.path(),
        password.as_ref(),
        Limits::DEFAULT,
        ctx,
    )?;
    ctx.set_progress(crate::JobProgress {
        files_total: entries.len() as u64,
        bytes_total: entries.iter().map(|entry| entry.size).sum(),
        current: Some(Location::local(archive)),
        ..crate::JobProgress::default()
    });
    let mut arguments = ["t", "-y", "-bd"].map(std::ffi::OsString::from).to_vec();
    arguments.extend(code_page_switches(archive, ctx));
    let command = seven_zip_command(&arguments, archive, password.is_some());
    run_archive_tool(command, archive, password.as_ref(), true, None, ctx)
}

/// Tests a RAR archive with the tool that lists it (`7z t` or `unrar t`; encrypted
/// content needs 7-Zip, see `rar_entries`).
pub(super) fn test_rar(archive: &Path, ctx: &JobCtx) -> Result<(), VfsError> {
    let password = remembered_password(archive, ctx);
    let (_, tool, needs_unrar) = rar_entries(archive, password.as_ref(), Limits::DEFAULT, ctx)?;
    ctx.set_progress(crate::JobProgress {
        files_total: 1,
        current: Some(Location::local(archive)),
        ..crate::JobProgress::default()
    });
    let seven_zip = tool.kind == crate::vfs::rar::ToolKind::SevenZip;
    let password = password.filter(|_| seven_zip);
    let command = if seven_zip {
        seven_zip_tool_command(
            &tool.path,
            &["t", "-y", "-bd"].map(std::ffi::OsString::from),
            archive,
            password.is_some(),
        )
    } else {
        let mut command = Command::new(&tool.path);
        crate::platform::host_env::restore_host_env(&mut command);
        crate::vfs::archive::tool::english_messages(&mut command);
        crate::vfs::archive::tool::no_console_window(&mut command);
        command.args(test_unrar_arguments(archive));
        command
    };
    run_archive_tool(command, archive, password.as_ref(), seven_zip, None, ctx)
        .map_err(|error| old_volumes_error(error, needs_unrar, archive))
}

/// A failure of 7-Zip on a volume set made by RAR 2.x or older when `unrar` is not installed
/// (`needs_unrar`): 7-Zip fails the CRC check of a member continued into the next volume, so
/// the error says that the archive needs `unrar`. Only a failure of the tool is replaced:
/// cancelling, password errors and errors of the target folder stay as they are.
pub(super) fn old_volumes_error(error: VfsError, needs_unrar: bool, archive: &Path) -> VfsError {
    if needs_unrar && matches!(error, VfsError::InvalidArchive { .. }) {
        invalid(archive, crate::vfs::rar::OLD_VOLUMES_MESSAGE)
    } else {
        error
    }
}

/// Reads the archive being rebuilt, failing once the job is cancelled (the
/// `zip` crate copies a kept member in one go).
pub(super) struct CancellableFile<'a> {
    pub(super) file: File,
    pub(super) cancel: &'a crate::CancelToken,
}

impl Read for CancellableFile<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        self.file.read(buffer)
    }
}

impl Seek for CancellableFile<'_> {
    fn seek(&mut self, position: io::SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}
