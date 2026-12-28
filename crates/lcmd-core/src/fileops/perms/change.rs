//! [`PermissionChange`] and the [`ChangeAttributes`] job.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::i18n::gettext;
use crate::jobs::FailureText;
use crate::jobs::{JobCtx, JobError, JobKind, Operation, Outcome, PauseControl, Plan};
use crate::policy::{AttributeChange, Denial, DenialCode};
use crate::{CancelToken, Location, VfsError};

use super::apply::{self, AttributeFailure, Walker};
use super::{mode, remote};

/// Bits to set and bits to clear; every other bit is kept.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BitChange {
    pub set: u32,
    pub clear: u32,
}

impl BitChange {
    pub const NONE: Self = Self { set: 0, clear: 0 };

    pub const fn set(bits: u32) -> Self {
        Self {
            set: bits,
            clear: 0,
        }
    }

    pub const fn clear(bits: u32) -> Self {
        Self {
            set: 0,
            clear: bits,
        }
    }

    /// Exactly `bits` within `mask`: the others in `mask` are cleared.
    pub const fn exactly(bits: u32, mask: u32) -> Self {
        Self {
            set: bits & mask,
            clear: !bits & mask,
        }
    }

    pub const fn is_empty(self) -> bool {
        self.set == 0 && self.clear == 0
    }

    /// `bits` with the change applied (a bit in both `set` and `clear` is set).
    pub const fn apply(self, bits: u32) -> u32 {
        (bits & !self.clear) | self.set
    }
}

/// What to change on an entry. Empty fields keep what the entry has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PermissionChange {
    /// Unix permission bits ([`mode::PERMISSION_BITS`]). Not applied to symbolic links
    /// (Linux cannot change a link's mode; `chmod` would change the target).
    pub mode: BitChange,
    /// Windows attribute bits ([`super::win::SETTABLE`]; others are ignored).
    pub attributes: BitChange,
    /// New owner (uid); applied to links themselves (`lchown`).
    pub owner: Option<u32>,
    /// New group (gid); applied to links themselves.
    pub group: Option<u32>,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
}

impl PermissionChange {
    pub fn is_empty(&self) -> bool {
        self.mode.is_empty()
            && self.attributes.is_empty()
            && self.owner.is_none()
            && self.group.is_none()
            && self.modified.is_none()
            && self.accessed.is_none()
    }

    /// The kinds of change it contains, for the policy.
    pub fn attribute_changes(&self) -> Vec<AttributeChange> {
        let mut changes = Vec::new();
        if !self.mode.is_empty() {
            changes.push(AttributeChange::Permissions);
        }
        if self.owner.is_some() || self.group.is_some() {
            changes.push(AttributeChange::Ownership);
        }
        if self.modified.is_some() || self.accessed.is_some() {
            changes.push(AttributeChange::Times);
        }
        if !self.attributes.is_empty() {
            changes.push(AttributeChange::WindowsAttributes);
        }
        changes
    }
}

/// Which entries inside selected folders get a change too. The selected entries
/// themselves always do (files the files' change, folders the folders' change);
/// symbolic links inside are never followed.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Recursion {
    /// Only the selected entries.
    #[default]
    None,
    /// Everything inside, at any depth.
    All,
    /// Files (and links and special files) inside, at any depth.
    FilesOnly,
    /// Folders inside, at any depth.
    FoldersOnly,
}

/// Folders nested deeper than this below a selected folder are not changed (each
/// level keeps a directory open), reported as an error.
pub(super) const MAX_DEPTH: usize = 256;

/// The job changing permissions, owner, group, times or Windows attributes of
/// `targets` (native paths, or locations of a backend with
/// [`VfsCaps::CHANGE_ATTRIBUTES`](crate::VfsCaps::CHANGE_ATTRIBUTES), where only
/// permissions and modification times can change), with `chmod`/`lchown` semantics: symbolic links are never
/// followed (when recursing, nor for the selected entries), their mode is never
/// changed, their owner and times are changed on the link itself. Errors are
/// reported per entry and the job continues with the others.
///
/// Folders get [`ChangeAttributes::folders`], everything else
/// [`ChangeAttributes::files`]; contents of selected folders as [`Recursion`] says.
/// A folder whose change takes away read or search permission is changed after its
/// contents, otherwise before (so a change that grants access can descend).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeAttributes {
    pub targets: Vec<Location>,
    pub files: PermissionChange,
    pub folders: PermissionChange,
    pub recursion: Recursion,
}

impl ChangeAttributes {
    /// The same change for every selected entry, nothing inside folders.
    pub fn new(targets: Vec<Location>, change: PermissionChange) -> Self {
        Self {
            targets,
            files: change,
            folders: change,
            recursion: Recursion::None,
        }
    }

    #[must_use]
    pub fn with_recursion(mut self, recursion: Recursion) -> Self {
        self.recursion = recursion;
        self
    }

    /// A separate change for folders.
    #[must_use]
    pub fn with_folder_change(mut self, change: PermissionChange) -> Self {
        self.folders = change;
        self
    }

    /// `chmod`'s `X`: execute bits the change sets are set on folders only (files keep
    /// theirs).
    #[must_use]
    pub fn exec_only_for_folders(mut self) -> Self {
        self.files.mode.set &= !mode::ALL_EXEC;
        self
    }

    /// Whether every target is changed through its backend instead of native paths.
    fn through_backend(&self, ctx: &JobCtx) -> bool {
        self.targets.iter().all(|target| {
            !matches!(target, Location::Local(_))
                && ctx
                    .registry
                    .resolve(target)
                    .info(target)
                    .allows(crate::VfsCaps::CHANGE_ATTRIBUTES)
        })
    }

    fn run_through_backend(&self, ctx: &mut JobCtx) -> Outcome {
        let change = NativeChange {
            files: &self.files,
            folders: &self.folders,
            recursion: self.recursion,
        };
        let registry = ctx.registry.clone();
        let cancel = ctx.cancel.clone();
        let pause = ctx.pause.clone();
        let mut done = 0;
        let mut progress = |location: &Location| {
            done += 1;
            let mut progress = ctx.progress();
            progress.files_done = done;
            progress.current = Some(location.clone());
            ctx.set_progress(progress);
        };
        let errors = remote::apply(
            &registry,
            &self.targets,
            &change,
            &cancel,
            &pause,
            &mut progress,
        );
        if cancel.is_cancelled() {
            Outcome::Cancelled
        } else {
            Outcome::from_results(errors, Vec::new())
        }
    }

    fn validate(&self) -> Result<(), VfsError> {
        // `u32::MAX` is `-1`, "keep" for chown(2).
        for change in [&self.files, &self.folders] {
            if change.owner == Some(u32::MAX) || change.group == Some(u32::MAX) {
                return Err(VfsError::Denied(Denial::new(
                    DenialCode::Unsupported,
                    gettext("The owner or group is not valid"),
                )));
            }
        }
        Ok(())
    }
}

/// Native paths of `targets`, or a denial for the first one that has none.
fn native_paths(targets: &[Location]) -> Result<Vec<PathBuf>, VfsError> {
    targets
        .iter()
        .map(|target| match target {
            Location::Local(path) => Ok(path.clone()),
            _ => Err(VfsError::Denied(Denial::new(
                DenialCode::NotLocal,
                gettext("Changing attributes works only in local folders"),
            ))),
        })
        .collect()
}

impl Operation for ChangeAttributes {
    fn kind(&self) -> JobKind {
        JobKind::ChangeAttributes
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(&self.targets, None)
    }

    fn locations(&self) -> Option<Vec<Location>> {
        Some(self.targets.clone())
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        self.validate()?;
        let mut needed = self.files.attribute_changes();
        for change in self.folders.attribute_changes() {
            if !needed.contains(&change) {
                needed.push(change);
            }
        }
        let mut seen = HashSet::new();
        for target in &self.targets {
            if !seen.insert(target) {
                continue;
            }
            let editable = super::editable(&ctx.registry.resolve(target).info(target));
            for change in &needed {
                editable.get(*change).clone().map_err(VfsError::Denied)?;
            }
        }
        if self.through_backend(ctx) {
            let files = remote::count(&ctx.registry, &self.targets, self.recursion, &ctx.cancel)?;
            return Ok(Plan { files, bytes: 0 });
        }
        let paths = native_paths(&self.targets)?;
        // Elevated: the helper walks the folders with its rights.
        let files = match ctx.registry.elevation() {
            Some(helper) => helper.count_attributes(&paths, self.recursion, &ctx.cancel)?,
            None => count_native(&paths, self.recursion, &ctx.cancel)?,
        };
        Ok(Plan { files, bytes: 0 })
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        if self.through_backend(ctx) {
            return self.run_through_backend(ctx);
        }
        let paths = match native_paths(&self.targets) {
            Ok(paths) => paths,
            Err(error) => return Outcome::Failed(FailureText::of(&error)),
        };
        let mut done = 0;
        let mut progress = |path: &std::path::Path| {
            done += 1;
            let mut progress = ctx.progress();
            progress.files_done = done;
            progress.current = Some(Location::Local(path.to_path_buf()));
            ctx.set_progress(progress);
        };
        let change = NativeChange {
            files: &self.files,
            folders: &self.folders,
            recursion: self.recursion,
        };
        let failures = match ctx.registry.elevation() {
            // In the helper; pausing waits for the whole change to finish there.
            Some(helper) => {
                match helper.change_attributes(&paths, &change, &ctx.cancel, &mut progress) {
                    Ok(failures) => failures,
                    Err(VfsError::Cancelled) => return Outcome::Cancelled,
                    Err(error) => return Outcome::Failed(FailureText::of(&error)),
                }
            }
            None => apply_native(&paths, &change, &ctx.cancel, &ctx.pause, &mut progress),
        };
        let errors: Vec<JobError> = failures
            .into_iter()
            .map(AttributeFailure::into_job_error)
            .collect();
        if ctx.cancel.is_cancelled() {
            Outcome::Cancelled
        } else {
            Outcome::from_results(errors, Vec::new())
        }
    }
}

/// What [`apply_native`] changes: files and folders as in [`ChangeAttributes`].
#[derive(Clone, Copy, Debug)]
pub struct NativeChange<'a> {
    pub files: &'a PermissionChange,
    pub folders: &'a PermissionChange,
    pub recursion: Recursion,
}

/// Applies `change` to the native `paths` as the [`ChangeAttributes`] job does,
/// without a job: `progress` is called once per entry done, and the failures are
/// returned. The elevation helper runs it for an elevated job
/// ([`crate::elevate::helper`]); the job itself calls it too.
pub fn apply_native(
    paths: &[PathBuf],
    change: &NativeChange<'_>,
    cancel: &CancelToken,
    pause: &PauseControl,
    progress: &mut dyn FnMut(&Path),
) -> Vec<AttributeFailure> {
    apply_each(paths, change, cancel, pause, progress, apply::apply_tree)
}

fn apply_each(
    paths: &[PathBuf],
    change: &NativeChange<'_>,
    cancel: &CancelToken,
    pause: &PauseControl,
    progress: &mut dyn FnMut(&Path),
    apply_tree: impl Fn(&mut Walker<'_>, &Path),
) -> Vec<AttributeFailure> {
    let mut walker = Walker {
        files: change.files,
        folders: change.folders,
        recursion: change.recursion,
        cancel,
        pause,
        progress,
        failures: Vec::new(),
    };
    for path in paths {
        if walker.cancel.is_cancelled() {
            break;
        }
        apply_tree(&mut walker, path);
    }
    walker.failures
}

/// [`apply_native`] where `guard` finds the paths and may refuse entries.
#[cfg(target_os = "linux")]
pub(crate) fn apply_guarded(
    paths: &[PathBuf],
    change: &NativeChange<'_>,
    cancel: &CancelToken,
    pause: &PauseControl,
    progress: &mut dyn FnMut(&Path),
    guard: &dyn apply::Guard,
) -> Vec<AttributeFailure> {
    apply_each(paths, change, cancel, pause, progress, |walker, path| {
        apply::linux::apply_tree_guarded(walker, path, guard);
    })
}

/// How many entries [`apply_native`] will visit (for progress): the paths and, when
/// recursing, what is inside them, without following links.
///
/// # Errors
///
/// [`VfsError::Cancelled`] when `cancel` is cancelled.
pub fn count_native(
    paths: &[PathBuf],
    recursion: Recursion,
    cancel: &CancelToken,
) -> Result<u64, VfsError> {
    apply::count(paths, recursion, cancel)
}

/// [`count_native`] where `guard` finds the paths.
#[cfg(target_os = "linux")]
pub(crate) fn count_guarded(
    paths: &[PathBuf],
    recursion: Recursion,
    cancel: &CancelToken,
    guard: &dyn apply::Guard,
) -> Result<u64, VfsError> {
    apply::linux::count(paths, recursion, cancel, guard)
}
