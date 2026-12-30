//! Carrying out a synchronization: the steps [`plan_sync`](super::plan_sync)
//! makes and the one job that runs them.
//!
//! An item that cannot be copied or deleted is asked about (retry, skip,
//! abort) and the other steps go on. What depends on a step that did not
//! succeed does not run:
//!
//! - a replacement (an item of another type takes the place of the old one)
//!   never loses the old item before the new one is complete: the old item is
//!   renamed aside in its folder, the new one is copied, and only then the old
//!   one is deleted. When a step of the replacement fails or the job is
//!   cancelled, what was copied is removed and the old item gets its name
//!   back. An old item that cannot be renamed is not replaced. The steps of a
//!   replacement follow each other (the plan sees to that);
//! - an item that is no longer as the comparison saw it (see `check.rs`) is
//!   left alone, without a question, and listed in the job's result;
//! - once something could not be copied, nothing more is deleted or replaced.
//!   A deletion may be of the old version of what failed (a renamed folder, a
//!   name that differs only in case), which the plan cannot know.
//!
//! What is left out for these reasons is listed in the job's result. (A
//! synchronization never moves.)

use std::collections::HashSet;
use std::io::Read;
use std::path::PathBuf;

use super::check::{Check, Seen, Stale, Target};
use super::folders::{NewFolder, NewFolders};
use super::plan::kept_attributes;
use crate::i18n::{Fill, gettext};
use crate::jobs::FailureText;
use crate::jobs::{
    DeleteMode, ErrorAction, ItemErrors, JobCtx, JobError, JobKind, LeftOutLinks, Operation,
    Outcome, Plan, VfsErrorCompat,
};
use crate::ops::conflict::rename_to_free;
use crate::ops::owner::{self, Written};
use crate::ops::{Delete, DeleteOptions, Mkdir, rename_sibling, source_name};
use crate::policy::{Denial, DenialCode, FsOperation, OpContext};
use crate::unfinished::Unfinished;
use crate::vfs::{CancelToken, CaseSensitivity, DirectoryModel, ReadOnlyFolders};
use crate::{EntryKind, Location, Side, VfsError};

/// What a step of a synchronization does, as far as the others depend on it.
pub(super) enum Role {
    /// Copies an item.
    Copy,
    /// Deletes an item.
    Delete,
    /// Takes the item of another type that `source` replaces out of the way.
    /// It is deleted (`recursive`: with a folder's contents) only after the
    /// steps that follow for the same row have put the new item in place.
    ReplaceDelete {
        source: Location,
        kind: EntryKind,
        old_is_dir: bool,
        recursive: bool,
    },
    /// Makes a folder that the steps after it copy into (it may replace a
    /// deleted item).
    Folder,
    /// Makes the empty folders (this many), after everything else.
    EmptyFolders(usize),
    /// Gives the destination the source's spelling of its name, after its
    /// contents were copied (`copied`), or as all there is to do.
    Rename { to: Location, copied: bool },
}

/// An empty folder to make.
pub(super) struct EmptyFolder {
    pub(super) source: Seen,
    pub(super) at: Location,
    /// Its row.
    pub(super) path: PathBuf,
}

/// One operation of a synchronization, with the number of items it adds to the
/// job's count, which it reaches and never passes, whatever it counts itself.
pub struct SyncStep {
    operation: Box<dyn Operation>,
    pub(super) role: Role,
    /// The side the step changes, and the row it is for.
    pub(super) side: Side,
    pub(super) path: PathBuf,
    /// What the step is about: what a copy reads, else what is changed.
    pub(super) location: Location,
    files: u64,
    /// What has to be as the comparison saw it.
    pub(super) check: Check,
    /// The folders an [`Role::EmptyFolders`] step makes, and their sources.
    pub(super) folders: Vec<EmptyFolder>,
}

impl SyncStep {
    pub(super) fn new(
        operation: impl Operation + 'static,
        role: Role,
        side: Side,
        path: PathBuf,
        location: Location,
        files: u64,
        check: Check,
    ) -> Self {
        Self {
            operation: Box::new(operation),
            role,
            side,
            path,
            location,
            files,
            check,
            folders: Vec::new(),
        }
    }

    /// The step that makes the empty folders, after everything else.
    pub(super) fn empty_folders(folders: Vec<EmptyFolder>, tolerance: u64) -> Self {
        let first = folders[0].at.clone();
        let sources = folders.iter().map(|folder| folder.source.at.clone());
        let mut step = Self::new(
            Mkdir::many(folders.iter().map(|folder| folder.at.clone()).collect())
                .like(sources.collect(), kept_attributes()),
            Role::EmptyFolders(folders.len()),
            Side::Right,
            PathBuf::new(),
            first,
            0,
            Check {
                tolerance,
                ..Check::none()
            },
        );
        step.folders = folders;
        step
    }

    /// The number of rows of the comparison that `steps` change, for the
    /// job's result: a replacement is several steps for one row, and one step
    /// makes all the empty folders.
    #[must_use]
    pub fn rows(steps: &[Self]) -> usize {
        let mut rows = HashSet::new();
        let mut folders = 0;
        for step in steps {
            match step.role {
                Role::EmptyFolders(count) => folders += count,
                _ => {
                    rows.insert((step.side, step.path.as_path()));
                }
            }
        }
        rows.len() + folders
    }
}

impl Operation for SyncStep {
    fn kind(&self) -> JobKind {
        self.operation.kind()
    }

    fn locations(&self) -> Option<Vec<Location>> {
        self.operation.locations()
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        self.operation.plan(ctx)
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let end = ctx.progress().files_done.saturating_add(self.files);
        ctx.limit_items(Some(end));
        let outcome = self.operation.run(ctx);
        ctx.limit_items(None);
        if outcome.is_success() {
            ctx.items_done(end);
            ctx.publish_progress();
        }
        outcome
    }

    fn set_undo(&mut self, recorder: crate::undo::UndoRecorder) {
        self.operation.set_undo(recorder);
    }

    fn set_comment_sync(&mut self, sync: crate::comments::CommentSync) {
        self.operation.set_comment_sync(sync);
    }
}

/// The job of a synchronization: its steps, in order.
pub struct SyncRun {
    steps: Vec<SyncStep>,
    roots: (Location, Location),
    total: Plan,
}

/// Whether `at` is in the folder `root`, by its address.
fn is_in(at: &Location, root: &Location) -> bool {
    let mut outer = Some(at.clone());
    while let Some(folder) = outer {
        if folder == *root {
            return true;
        }
        outer = crate::parent_location(&folder);
    }
    false
}

/// What the steps run so far mean for the later ones.
#[derive(Default)]
struct State {
    errors: Vec<JobError>,
    skipped: Vec<Location>,
    links: LeftOutLinks,
    /// Something could not be copied: nothing more is deleted.
    copy_failed: bool,
    /// Rows whose old item stayed: nothing goes in their place or below.
    blocked: Vec<(Side, PathBuf)>,
    /// Rows that could not be copied: they keep their names.
    failed: HashSet<(Side, PathBuf)>,
}

impl State {
    fn leave_out(&mut self, location: &Location, message: impl Into<FailureText>) {
        self.errors.push(JobError {
            location: location.clone(),
            message: message.into(),
        });
    }
}

impl SyncRun {
    /// `files` and `bytes` are what the job's progress counts.
    #[must_use]
    pub fn new(steps: Vec<SyncStep>, roots: (Location, Location), files: u64, bytes: u64) -> Self {
        Self {
            steps,
            roots,
            total: Plan { files, bytes },
        }
    }

    /// What the steps write, for each side.
    fn written(&self) -> [Written; 2] {
        let mut written =
            [&self.roots.0, &self.roots.1].map(|target| Written::new(Vec::new(), target));
        for step in &self.steps {
            let side = &mut written[usize::from(step.side == Side::Right)];
            match step.role {
                Role::Copy => side.sources.push(step.location.clone()),
                Role::Folder => {
                    let source = step.check.source.as_ref();
                    side.folders.extend(source.map(|source| source.at.clone()));
                }
                Role::EmptyFolders(_) => {
                    for folder in &step.folders {
                        let right =
                            is_in(&folder.at, &self.roots.1) && !is_in(&folder.at, &self.roots.0);
                        written[usize::from(right)]
                            .folders
                            .push(folder.source.at.clone());
                    }
                }
                Role::Delete | Role::ReplaceDelete { .. } | Role::Rename { .. } => {}
            }
        }
        written
    }
}

impl Operation for SyncRun {
    fn kind(&self) -> JobKind {
        JobKind::Copy
    }

    fn locations(&self) -> Option<Vec<Location>> {
        Some(vec![self.roots.0.clone(), self.roots.1.clone()])
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        if ctx.registry.is_elevated() {
            owner::decide(ctx, &self.written(), false)?;
        }
        Ok(self.total.clone())
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let mut state = State::default();
        // The replacement whose new item is being put in place.
        let mut replacing: Option<Replacement> = None;
        // An operation ended as cancelled, with or without the job's token.
        let mut cancelled = false;
        let mut new_folders = NewFolders::default();
        for index in 0..self.steps.len() {
            ctx.wait_if_paused();
            if ctx.cancel.is_cancelled() {
                cancelled = true;
                break;
            }
            let step = &mut self.steps[index];
            let end = ctx.progress().files_done.saturating_add(step.files);
            let wanted = new_folders.missing(ctx, step);
            let succeeded = run_step(step, ctx, &mut state, &mut replacing, &wanted);
            // Also what a step made that failed or was cancelled.
            new_folders.made(ctx, step, wanted, matches!(succeeded, Ok(true)));
            cancelled = succeeded.is_err() || ctx.cancel.is_cancelled();
            if cancelled {
                break;
            }
            let succeeded = succeeded.is_ok_and(|succeeded| succeeded);
            let step = &self.steps[index];
            if !succeeded && !matches!(step.role, Role::Rename { .. }) {
                state.failed.insert((step.side, step.path.clone()));
            }
            if let Some(replacement) = replacing.take() {
                if !succeeded {
                    state
                        .blocked
                        .push((replacement.side, replacement.path.clone()));
                    state.leave_out(
                        &replacement.original,
                        gettext(
                            "not replaced: the new item could not be copied in full, so the old one is kept",
                        ),
                    );
                    put_back(ctx, &replacement, &mut state);
                    new_folders.forget(replacement.side, &replacement.path);
                } else if self
                    .steps
                    .get(index + 1)
                    .is_some_and(|next| replacement.covers(next))
                {
                    replacing = Some(replacement);
                } else {
                    delete_old(ctx, &replacement, &mut state);
                }
            }
            if ctx.aborted() {
                break;
            }
            // Left out or failed, it is finished.
            ctx.items_done(end);
        }
        // Cancelled or aborted in the middle of a replacement.
        if let Some(replacement) = replacing {
            put_back(ctx, &replacement, &mut state);
            new_folders.forget(replacement.side, &replacement.path);
        }
        new_folders.finish(ctx, |source, message| state.leave_out(source, message));
        ctx.publish_progress();
        if (cancelled || ctx.cancel.is_cancelled()) && !ctx.reports_despite_cancel() {
            return Outcome::Cancelled;
        }
        Outcome::from_results(state.errors, state.skipped).with_links(state.links)
    }
}

/// An old item that was renamed aside, until its replacement is complete.
struct Replacement {
    side: Side,
    path: PathBuf,
    /// Its name, which the new item gets.
    original: Location,
    /// Where it is meanwhile.
    aside: Location,
    recursive: bool,
    /// Something else appeared under the name meanwhile: it stays.
    occupied: bool,
    _unfinished: Unfinished,
}

impl Replacement {
    fn covers(&self, step: &SyncStep) -> bool {
        // The new item's rename comes when the replacement is over: it is
        // no part that could fail it.
        !matches!(step.role, Role::Rename { .. })
            && step.side == self.side
            && step.path.starts_with(&self.path)
    }
}

/// Removes what was copied for `replacement` and gives the old item its name
/// back. When that fails, the job says where the old item is.
fn put_back(ctx: &JobCtx, replacement: &Replacement, state: &mut State) {
    let Replacement {
        original, aside, ..
    } = replacement;
    if replacement.occupied {
        ctx.report_despite_cancel();
        state.leave_out(
            aside,
            // Translators: {path} is where the old item belongs, {aside} is where
            // it is now.
            gettext(
                "something else appeared at {path}, so the old item was not moved back; it is now at {aside}",
            )
            .fill(&[("path", original), ("aside", aside)]),
        );
        return;
    }
    let vfs = ctx.registry.resolve(original);
    let result = ctx.with_archive_password(|| {
        // The name was free after the old item left it: what is there now was
        // made by this run.
        match vfs.stat(original) {
            Ok(_) => vfs.remove_tree(
                original,
                ReadOnlyFolders::MakeWritable,
                &CancelToken::default(),
            )?,
            Err(missing) if missing.is_not_found() => {}
            Err(error) => return Err(error),
        }
        rename_to_free(vfs.as_ref(), aside, original)
    });
    if let Err(error) = result {
        ctx.report_despite_cancel();
        state.leave_out(
            aside,
            ctx.error_text(&VfsErrorCompat::of(&error, original)).map(|error| {
                // Translators: {path} is where the old item belongs, {error} says why it
                // could not go back there, {aside} is where it is now.
                gettext(
                    "the old item could not be moved back to {path} ({error}); it is now at {aside}",
                )
                .fill(&[("path", original), ("error", &error), ("aside", aside)])
            }),
        );
    }
}

/// Deletes the old item: the new one is in its place.
fn delete_old(ctx: &mut JobCtx, replacement: &Replacement, state: &mut State) {
    ctx.replaced(&replacement.original);
    let mut delete = Delete::with_options(
        vec![replacement.aside.clone()],
        DeleteOptions {
            recursive: replacement.recursive,
            mode: DeleteMode::Permanent,
        },
    );
    // Counted with the copy of its replacement.
    let done = ctx.progress().files_done;
    ctx.limit_items(Some(done));
    let outcome = delete.run(ctx);
    ctx.limit_items(None);
    match outcome {
        Outcome::Ok | Outcome::NoMatches => return,
        Outcome::Cancelled => {}
        Outcome::Failed(message) => state.leave_out(&replacement.aside, message),
        Outcome::Partial {
            errors,
            skipped,
            links,
        } => {
            state.links.append(links);
            state.errors.extend(errors);
            state.skipped.extend(skipped);
        }
    }
    ctx.report_despite_cancel();
    state.leave_out(
        &replacement.aside,
        // Translators: {path} is where the old item, or what is left of it, is now.
        gettext("replaced, but the old item could not be deleted: it is now at {path}")
            .fill(&[("path", &replacement.aside)]),
    );
}

/// Runs one step unless what it depends on failed: `false` when it did not
/// succeed. `Err`: cancelled.
fn run_step(
    step: &mut SyncStep,
    ctx: &mut JobCtx,
    state: &mut State,
    replacing: &mut Option<Replacement>,
    wanted: &[NewFolder],
) -> Result<bool, VfsError> {
    if state
        .blocked
        .iter()
        .any(|(side, path)| *side == step.side && step.path.starts_with(path))
    {
        return Ok(false);
    }
    if state.copy_failed {
        match step.role {
            Role::Delete => {
                state.leave_out(
                    &step.location,
                    gettext("not deleted: not everything could be copied"),
                );
                return Ok(false);
            }
            Role::ReplaceDelete { .. } => {
                state.leave_out(
                    &step.location,
                    gettext("not replaced: not everything could be copied"),
                );
                state.blocked.push((step.side, step.path.clone()));
                return Ok(false);
            }
            Role::Copy | Role::Folder | Role::EmptyFolders(_) | Role::Rename { .. } => {}
        }
    }
    if let Role::Rename { copied: true, .. } = step.role
        && state.failed.contains(&(step.side, step.path.clone()))
    {
        return Ok(false);
    }
    if !as_compared(step, ctx, state, replacing)? {
        return Ok(false);
    }
    if let Role::Rename { to, copied } = &step.role {
        return rename(ctx, &step.location, to, *copied, state);
    }
    // What would be replaced stays unless its replacement can be read.
    if let Role::ReplaceDelete { source, kind, .. } = &step.role
        && !asking(ctx, source, state, plain, |ctx| readable(ctx, source, kind))?
    {
        state.copy_failed = true;
        state.blocked.push((step.side, step.path.clone()));
        return Ok(false);
    }
    let operation = &mut step.operation;
    let planned = asking(ctx, &step.location, state, plain, |ctx| {
        operation.plan(ctx).map(|_| ())
    })?;
    if let Role::ReplaceDelete {
        old_is_dir,
        recursive,
        ..
    } = step.role
    {
        let aside = if planned {
            move_aside(ctx, &step.location, old_is_dir, recursive, state)?
        } else {
            None
        };
        let Some((aside, unfinished)) = aside else {
            state.blocked.push((step.side, step.path.clone()));
            return Ok(false);
        };
        *replacing = Some(Replacement {
            side: step.side,
            path: step.path.clone(),
            original: step.location.clone(),
            aside,
            recursive,
            occupied: false,
            _unfinished: unfinished,
        });
        return Ok(true);
    }
    if planned {
        NewFolders::make_way(ctx, step, wanted);
    }
    let succeeded = planned
        && match step.run(ctx) {
            Outcome::Ok | Outcome::NoMatches => true,
            Outcome::Cancelled => return Err(VfsError::Cancelled),
            Outcome::Failed(message) => {
                state.leave_out(&step.location, message);
                false
            }
            Outcome::Partial {
                errors,
                mut skipped,
                links,
            } => {
                state.links.append(links);
                state.errors.extend(errors);
                // The copy found something where nothing was a moment ago.
                if let Some(target) = step.check.expects_absent()
                    && let Some(found) = skipped.iter().position(|item| *item == step.location)
                {
                    skipped.remove(found);
                    let target = target.clone();
                    keep_what_appeared(step, replacing);
                    leave_stale(state, &step.role, Stale::Target(target));
                }
                state.skipped.extend(skipped);
                false
            }
        };
    if !succeeded {
        match step.role {
            Role::Copy | Role::EmptyFolders(_) => state.copy_failed = true,
            Role::Folder => {
                state.copy_failed = true;
                state.blocked.push((step.side, step.path.clone()));
            }
            Role::ReplaceDelete { .. } | Role::Delete | Role::Rename { .. } => {}
        }
    }
    Ok(succeeded)
}

/// Renames `from` to `to`, which differs only in case; `false` when it was
/// left out, which the job's result says (the copy, if there was one, stays).
/// `Err`: cancelled.
fn rename(
    ctx: &JobCtx,
    from: &Location,
    to: &Location,
    copied: bool,
    state: &mut State,
) -> Result<bool, VfsError> {
    let vfs = ctx.registry.resolve(from);
    let result = ctx.with_archive_password(|| {
        let info = vfs.info(from);
        crate::policy::check(FsOperation::Rename, &OpContext::new().source(&info))
            .map_err(VfsError::Denied)?;
        if info.traits.directories == DirectoryModel::Emulated && vfs.stat(from)?.is_dir() {
            return Err(VfsError::Denied(Denial {
                code: DenialCode::NameClash,
                reason: gettext("a folder on this storage cannot be renamed"),
            }));
        }
        // Where case is told apart, another item may have the name by now:
        // renaming onto it would remove it.
        if info.traits.case == CaseSensitivity::Sensitive {
            match vfs.stat(to) {
                Ok(_) => {
                    return Err(VfsError::Denied(Denial {
                        code: DenialCode::NameClash,
                        reason: gettext("another item has this name"),
                    }));
                }
                Err(missing) if missing.is_not_found() => {}
                Err(error) => return Err(error),
            }
            return rename_to_free(vfs.as_ref(), from, to);
        }
        vfs.rename(from, to)
    });
    let error = match result {
        Ok(()) => return Ok(true),
        Err(VfsError::Cancelled) => return Err(VfsError::Cancelled),
        Err(error) => error,
    };
    let message = if copied {
        // Translators: {name} is a file or folder name, {error} the reason.
        gettext("copied, but not renamed to {name}: {error}")
    } else {
        // Translators: {name} is a file or folder name, {error} the reason.
        gettext("not renamed to {name}: {error}")
    };
    let error = ctx.error_text(&VfsErrorCompat::of(&error, from));
    let name = source_name(to);
    state.leave_out(
        from,
        error.map(|error| {
            message
                .clone()
                .fill(&[("name", &name.to_string_lossy()), ("error", &error)])
        }),
    );
    Ok(false)
}

/// Looks again at what `step` changes and reads: `false` when something is not
/// as the comparison saw it, and the step is not to run.
fn as_compared(
    step: &mut SyncStep,
    ctx: &JobCtx,
    state: &mut State,
    replacing: &mut Option<Replacement>,
) -> Result<bool, VfsError> {
    if matches!(step.role, Role::EmptyFolders(_)) {
        return folders_as_compared(step, ctx, state);
    }
    let mut found = None;
    let check = &step.check;
    let looked = asking(ctx, &step.location, state, plain, |ctx| {
        found = check.run(ctx)?;
        Ok(())
    })?;
    if looked && found.is_none() {
        return Ok(true);
    }
    match step.role {
        Role::Copy | Role::EmptyFolders(_) => state.copy_failed = true,
        Role::Folder | Role::ReplaceDelete { .. } => {
            state.copy_failed = true;
            state.blocked.push((step.side, step.path.clone()));
        }
        Role::Delete | Role::Rename { .. } => {}
    }
    if let Some(stale) = found {
        if matches!(stale, Stale::Target(_)) {
            keep_what_appeared(step, replacing);
        }
        leave_stale(state, &step.role, stale);
    }
    Ok(false)
}

/// When `step` makes the new item of a replacement and something else is in
/// its place, that must not be removed to move the old item back.
fn keep_what_appeared(step: &SyncStep, replacing: &mut Option<Replacement>) {
    if let Some(replacement) = replacing
        && replacement.path == step.path
    {
        replacement.occupied = true;
    }
}

/// [`as_compared`] for the step that makes the empty folders: it goes on with
/// those that can be made.
fn folders_as_compared(
    step: &mut SyncStep,
    ctx: &JobCtx,
    state: &mut State,
) -> Result<bool, VfsError> {
    let mut wanted = Vec::new();
    let mut all = true;
    for EmptyFolder {
        source, at: target, ..
    } in &step.folders
    {
        let check = Check {
            tolerance: step.check.tolerance,
            source: Some(source.clone()),
            target: Some(Target::Folder(target.clone())),
        };
        let mut found = None;
        let looked = asking(ctx, target, state, plain, |ctx| {
            found = check.run(ctx)?;
            Ok(())
        })?;
        if looked && found.is_none() {
            wanted.push((source.at.clone(), target.clone()));
            continue;
        }
        all = false;
        if let Some(stale) = found {
            leave_stale(state, &step.role, stale);
        }
    }
    // One that is there by now is as good as made.
    wanted.retain(|(_, target)| ctx.registry.resolve(target).stat(target).is_err());
    let (sources, wanted) = wanted.into_iter().unzip();
    step.operation = Box::new(Mkdir::many(wanted).like(sources, kept_attributes()));
    state.copy_failed |= !all;
    Ok(true)
}

/// Lists what was left alone because it changed.
fn leave_stale(state: &mut State, role: &Role, outdated: Stale) {
    match (role, outdated) {
        (Role::Delete, Stale::Source(at) | Stale::Target(at)) => state.leave_out(
            &at,
            gettext("not deleted: changed since the comparison; compare again"),
        ),
        // Only of a folder that is deleted.
        (_, Stale::Contents { folder, items }) => {
            for item in items {
                state.leave_out(
                    &item,
                    gettext("new or changed since the comparison; compare again"),
                );
            }
            state.leave_out(
                &folder,
                gettext("not deleted: its contents changed since the comparison; compare again"),
            );
        }
        (Role::Rename { .. }, Stale::Source(at) | Stale::Target(at)) => state.leave_out(
            &at,
            gettext("not renamed: changed since the comparison; compare again"),
        ),
        (Role::ReplaceDelete { .. }, Stale::Source(at)) => state.leave_out(
            &at,
            gettext("not replaced: the source changed since the comparison; compare again"),
        ),
        (Role::ReplaceDelete { .. }, Stale::Target(at)) => state.leave_out(
            &at,
            gettext("not replaced: the target changed since the comparison; compare again"),
        ),
        (_, Stale::Source(at)) => state.leave_out(
            &at,
            gettext("not copied: the source changed since the comparison; compare again"),
        ),
        (_, Stale::Target(at)) => state.leave_out(
            &at,
            gettext("not copied: the target changed since the comparison; compare again"),
        ),
    }
}

/// Renames `old` to a free name beside it, so that the new item can be made in
/// its place while the old one still exists. `None` when it was left out: the
/// old item is not touched then.
fn move_aside(
    ctx: &JobCtx,
    old: &Location,
    old_is_dir: bool,
    recursive: bool,
    state: &mut State,
) -> Result<Option<(Location, Unfinished)>, VfsError> {
    let vfs = ctx.registry.resolve(old);
    // Renaming a folder of an object store copies every object, and a failure
    // leaves it in two halves.
    if old_is_dir && vfs.info(old).traits.directories == DirectoryModel::Emulated {
        state.leave_out(
            old,
            gettext(
                "not replaced: a folder on this storage cannot be renamed out of the way; delete it first, then synchronize again",
            ),
        );
        return Ok(None);
    }
    let mut aside = None;
    let moved = asking(
        ctx,
        old,
        state,
        // Translators: {error} says why renaming did not work.
        |error| {
            error.map(|error| {
                gettext("not replaced: the old item could not be renamed out of the way: {error}")
                    .fill(&[("error", &error)])
            })
        },
        |ctx| {
            ctx.with_archive_password(|| {
                crate::policy::check(
                    FsOperation::Rename,
                    &OpContext::new().source(&vfs.info(old)),
                )
                .map_err(VfsError::Denied)?;
                // Without its contents only an empty folder can be deleted.
                if old_is_dir && !recursive {
                    let mut empty = true;
                    vfs.read_dir(old, &ctx.cancel, &mut |batch| empty &= batch.is_empty())?;
                    if !empty {
                        return Err(VfsError::from_io(
                            old,
                            std::io::ErrorKind::DirectoryNotEmpty.into(),
                        ));
                    }
                }
                aside = Some(rename_to_free_name(vfs.as_ref(), old)?);
                Ok(())
            })
        },
    )?;
    Ok(if moved { aside } else { None })
}

/// The longest part of a name that goes into a temporary one, in bytes, so
/// that the temporary name is not too long for the file system.
const ASIDE_NAME_BYTES: usize = 200;

/// Renames `old` to `name.lcmd-old` (or `name.lcmd-old-2`, ...) in its folder,
/// never onto something that is there; returns where it is now.
fn rename_to_free_name(
    vfs: &dyn crate::Vfs,
    old: &Location,
) -> Result<(Location, Unfinished), VfsError> {
    let name = source_name(old).to_string_lossy().into_owned();
    let mut end = name.len().min(ASIDE_NAME_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    for number in 1..100 {
        let mut candidate = format!("{}.lcmd-old", &name[..end]);
        if number > 1 {
            candidate = format!("{candidate}-{number}");
        }
        let aside = rename_sibling(old, &candidate)?;
        match vfs.stat(&aside) {
            Ok(_) => continue,
            Err(missing) if missing.is_not_found() => {}
            Err(error) => return Err(error),
        }
        let unfinished = crate::unfinished::aside([(old, &aside)]);
        let Err(error) = rename_to_free(vfs, old, &aside) else {
            return Ok((aside, unfinished));
        };
        // A lost reply: the rename was made all the same.
        if vfs.stat(old).is_err_and(|e| e.is_not_found()) && vfs.stat(&aside).is_ok() {
            return Ok((aside, unfinished));
        }
        // Taken since it was found free: the next one.
        if error.is_already_exists() {
            continue;
        }
        return Err(error);
    }
    Err(VfsError::Denied(Denial {
        code: DenialCode::NameClash,
        reason: gettext("no free temporary name in the folder"),
    }))
}

/// The message of an error as it is.
fn plain(error: FailureText) -> FailureText {
    error
}

/// Does `work`, asking what to do when it fails: `false` when it was left out
/// (skipped or aborted), `Err` when the job was cancelled.
fn asking(
    ctx: &JobCtx,
    location: &Location,
    state: &mut State,
    message: impl Fn(FailureText) -> FailureText,
    mut work: impl FnMut(&JobCtx) -> Result<(), VfsError>,
) -> Result<bool, VfsError> {
    let mut item_errors = ItemErrors::default();
    loop {
        let error = match work(ctx) {
            Ok(()) => return Ok(true),
            Err(VfsError::Cancelled) => return Err(VfsError::Cancelled),
            Err(error) => error,
        };
        let compat = VfsErrorCompat::of(&error, location);
        let action = ctx.resolve_error(location.clone(), &compat, &mut item_errors);
        if action != ErrorAction::Retry {
            state.leave_out(location, message(ctx.error_text(&compat)));
            return Ok(false);
        }
    }
}

/// Whether `source` can be copied as far as looking tells: a file opens and
/// gives its first byte, a folder lists, anything else (a link copied as a
/// link, also a dangling one) is there.
fn readable(ctx: &JobCtx, source: &Location, kind: &EntryKind) -> Result<(), VfsError> {
    let vfs = ctx.registry.resolve(source);
    ctx.with_archive_password(|| match kind {
        EntryKind::Dir => vfs.read_dir(source, &ctx.cancel, &mut |_| {}),
        EntryKind::File => vfs
            .open_read_with_cancel(source, &ctx.cancel)?
            .read(&mut [0])
            .map(|_| ())
            .map_err(|error| VfsError::from_io(source, error)),
        EntryKind::Symlink { .. } | EntryKind::Special => {
            vfs.stat_with_cancel(source, &ctx.cancel).map(|_| ())
        }
    })
}
