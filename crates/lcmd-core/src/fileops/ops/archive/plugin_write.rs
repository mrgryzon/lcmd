//! Pack, adding and deleting for the archive types of plugins: one change of
//! the whole archive ([`crate::vfs::archive::rewritable`]), however many members it
//! is about. The conflict questions are those of [`super::additions`], and a
//! missing password is asked for like that of any archive.

use std::path::{Path, PathBuf};

use crate::i18n::gettext;
use crate::jobs::{JobCtx, JobError, Plan};
use crate::location::ArchivePath;
use crate::policy;
use crate::vfs::VfsCaps;
use crate::vfs::archive::rewritable::{Ability, Changes, CreateOptions, NewData, NewMember};
use crate::{EntryKind, Location, VfsError};

use super::additions::{self, Additions, Existing, Members};
use super::names::Backslashes;
use super::pack::{open_source, walk_sources};
use super::{AddToArchive, DeleteFromZip, PluginPack, SourceItem};

/// Whether a plugin reads the archive `path`.
pub(super) fn is_plugin_archive(path: &Path, ctx: &JobCtx) -> Result<bool, VfsError> {
    ctx.registry
        .archives()
        .is_plugin_archive(&Location::local(path), &ctx.cancel)
}

/// Lists the archive and refuses, with the reason, what cannot be done in it;
/// whether links can be added.
fn check(archive: &Path, needed: VfsCaps, ctx: &JobCtx) -> Result<bool, VfsError> {
    let archives = ctx.registry.archives();
    let container = Location::local(archive);
    let writing = ctx.with_archive_password(|| archives.writing(&container, &ctx.cancel))?;
    let info = ctx.registry.info(&Location::Archive {
        container: Box::new(container),
        inner: ArchivePath(PathBuf::new()),
    });
    if let Some(reason) = info.read_only {
        return Err(VfsError::Denied(policy::read_only(reason, &info)));
    }
    if !info.caps.contains(needed) {
        return Err(VfsError::Denied(policy::missing_capability(needed, &info)));
    }
    Ok(writing.is_some_and(|writing| writing.can(Ability::Links)))
}

/// Takes the links out of `items`: the reason goes to `errors`.
fn without_links(items: Vec<SourceItem>, errors: &mut Vec<JobError>) -> Vec<SourceItem> {
    items
        .into_iter()
        .filter(|item| {
            let link = matches!(item.kind, EntryKind::Symlink { .. });
            if link {
                errors.push(JobError {
                    location: Location::local(&item.path),
                    message: gettext("this archive type cannot store symbolic links").into(),
                });
            }
            !link
        })
        .collect()
}

fn new_member(item: &SourceItem) -> Result<NewMember, VfsError> {
    let data = match &item.kind {
        EntryKind::Dir => NewData::Folder,
        EntryKind::Symlink { target, .. } => NewData::Link(
            target
                .to_str()
                .ok_or_else(|| {
                    super::invalid(&item.path, gettext("the target of the link is not Unicode"))
                })?
                .to_owned(),
        ),
        EntryKind::File => NewData::File {
            source: item.path.clone(),
            size: item.size,
        },
        EntryKind::Special => return Err(VfsError::Unsupported),
    };
    Ok(NewMember {
        path: item.name.clone().into(),
        data,
        modified: Some(item.modified),
        mode: Some(item.mode),
        // Who asked knows what is there.
        replace: true,
    })
}

/// Shows the bytes a plugin says are done.
fn show(ctx: &JobCtx, done: u64) {
    let mut progress = ctx.progress();
    progress.bytes_done = done.min(progress.bytes_total);
    ctx.set_progress(progress);
}

/// Everything is done.
fn finished(ctx: &JobCtx) {
    let mut progress = ctx.progress();
    progress.bytes_done = progress.bytes_total;
    progress.files_done = progress.files_total;
    ctx.set_progress(progress);
}

/// Writes `items` into the new archive `output`; what is not in it goes to
/// `left_out`.
pub(super) fn pack(
    plugin: &PluginPack,
    items: &[SourceItem],
    output: &Path,
    ctx: &JobCtx,
    left_out: &mut Vec<JobError>,
) -> Result<(), VfsError> {
    let archives = ctx.registry.archives();
    let links = archives
        .creators()
        .find(|(format, _)| format.kind() == plugin.kind)
        .map(|(_, writing)| writing.can(Ability::Links))
        .ok_or_else(|| {
            super::invalid(
                output,
                // Translators: why packing failed.
                gettext("the plugin for this archive type is not available"),
            )
        })?;
    // Files that cannot be opened are asked about before the plugin sees them.
    let mut readable = Vec::with_capacity(items.len());
    for item in items {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        if !matches!(item.kind, EntryKind::File) {
            readable.push(item.clone());
        } else if let Some((_, item)) = open_source(item, ctx, left_out)? {
            readable.push(item);
        }
    }
    if !links {
        readable = without_links(readable, left_out);
    }
    if readable.is_empty() {
        // No empty archive is made of what was left out.
        return Ok(());
    }
    let add = readable
        .iter()
        .map(new_member)
        .collect::<Result<Vec<_>, _>>()?;
    let options = CreateOptions {
        level: plugin.level,
        password: plugin.password.clone(),
    };
    archives.create(&plugin.kind, output, add, &options, &ctx.cancel, &|done| {
        show(ctx, done);
    })?;
    finished(ctx);
    Ok(())
}

/// Asks about the names that are taken.
pub(super) fn plan_additions(job: &AddToArchive, ctx: &JobCtx) -> Result<Additions, VfsError> {
    let needed = VfsCaps::WRITE.union(VfsCaps::CREATE_DIR);
    let links = check(&job.archive, needed, ctx)?;
    let mut errors = Vec::new();
    let mut sources = walk_sources(&job.sources, ctx, Backslashes::Unknown, &mut errors)?;
    if !links {
        sources = without_links(sources, &mut errors);
    }
    let mut members = Members::default();
    let archives = ctx.registry.archives();
    for (path, member) in archives.members(&Location::local(&job.archive), &ctx.cancel)? {
        members.insert(
            path,
            Existing {
                is_dir: member.is_dir,
                size: (!member.is_dir).then_some(member.size),
                modified: member.modified,
                regular: !member.is_dir && member.link_target.is_none(),
                // Without an id the plugin would not know which one is meant.
                fixed: member.stored_name.is_some() && member.raw_name.is_none(),
                added: None,
            },
        );
    }
    let mut additions = additions::place(
        sources,
        &job.directory,
        &job.archive,
        members,
        job.conflict_policy,
        ctx,
    )?;
    errors.append(&mut additions.errors);
    additions.errors = errors;
    Ok(additions)
}

/// Adds what [`plan_additions`] decided; the names of `items` are complete.
pub(super) fn add(archive: &Path, items: &[SourceItem], ctx: &JobCtx) -> Result<(), VfsError> {
    let changes = Changes {
        add: items.iter().map(new_member).collect::<Result<_, _>>()?,
        ..Changes::default()
    };
    change(archive, &changes, ctx)
}

pub(super) fn plan_deletion(job: &DeleteFromZip, ctx: &JobCtx) -> Result<Plan, VfsError> {
    check(&job.archive, VfsCaps::REMOVE, ctx)?;
    Ok(Plan {
        files: job.members.len() as u64,
        bytes: 0,
    })
}

pub(super) fn delete(job: &DeleteFromZip, ctx: &JobCtx) -> Result<(), VfsError> {
    let changes = Changes {
        delete: job.members.clone(),
        ..Changes::default()
    };
    change(&job.archive, &changes, ctx)
}

fn change(archive: &Path, changes: &Changes, ctx: &JobCtx) -> Result<(), VfsError> {
    let archives = ctx.registry.archives();
    let container = Location::local(archive);
    ctx.with_archive_password(|| {
        archives.rewrite(&container, changes, &ctx.cancel, &|done| {
            show(ctx, done);
        })
    })?;
    finished(ctx);
    Ok(())
}
