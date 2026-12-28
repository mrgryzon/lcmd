use super::filtered::source_name;
use super::{CopyOptions, FolderAttributes};
use crate::jobs::FailureText;
use crate::jobs::{JobCtx, JobError, JobKind, Operation, Outcome, Plan};
use crate::policy::{self, FsOperation};
use crate::undo::{Action, UndoRecorder};
use crate::{Location, VfsError};

#[derive(Clone, Debug)]
pub struct Mkdir {
    pub locations: Vec<Location>,
    /// The folder the new ones are made in: nothing is made when it is gone.
    base: Option<Location>,
    /// The folders these are copies of, in the same order, and what of them is
    /// kept: a new folder is open to nobody its source is closed to. The caller
    /// [finishes](FolderAttributes::finish) them.
    like: Option<(Vec<Location>, CopyOptions)>,
    undo: Option<UndoRecorder>,
}

impl Mkdir {
    pub fn new(location: Location) -> Self {
        Self {
            locations: vec![location],
            base: None,
            like: None,
            undo: None,
        }
    }

    pub fn many(locations: Vec<Location>) -> Self {
        Self {
            locations,
            base: None,
            like: None,
            undo: None,
        }
    }

    /// Makes them as copies of `sources`.
    #[must_use]
    pub(crate) fn like(mut self, sources: Vec<Location>, options: CopyOptions) -> Self {
        self.like = Some((sources, options));
        self
    }

    /// Makes nothing when `base`, the folder shown, is gone meanwhile: a
    /// missing parent path is never made again.
    #[must_use]
    pub fn below(mut self, base: Location) -> Self {
        self.base = Some(base);
        self
    }
}

pub type MkdirOperation = Mkdir;

/// Removes the local `folder` if it is an empty folder: never a file or a link
/// that another program put under that name meanwhile.
fn remove_empty_folder(ctx: &JobCtx, folder: &Location) {
    let Location::Local(path) = folder else {
        return;
    };
    if !ctx.registry.is_elevated() {
        let _ = std::fs::remove_dir(path);
        return;
    }
    // Through the administrator helper: it removes whatever has the name, so
    // that is looked at first, without following a link.
    let vfs = ctx.registry.resolve(folder);
    if vfs.stat(folder).is_ok_and(|entry| entry.is_dir()) {
        let _ = vfs.remove(folder, false);
    }
}

/// The local folders that making `location` creates, itself first and the
/// topmost one last: none where it is there already.
fn missing_folders(ctx: &JobCtx, location: &Location) -> Vec<Location> {
    let Location::Local(path) = location else {
        return Vec::new();
    };
    // Above a `..` the path does not say what gets made.
    let plain = !path
        .components()
        .any(|part| part == std::path::Component::ParentDir);
    path.ancestors()
        .take(if plain { usize::MAX } else { 1 })
        .map(Location::local)
        .take_while(|folder| {
            ctx.registry
                .resolve(folder)
                .stat_with_cancel(folder, &ctx.cancel)
                .is_err_and(|error| error.is_not_found())
        })
        .collect()
}

impl Operation for Mkdir {
    fn kind(&self) -> JobKind {
        JobKind::Mkdir
    }

    fn route(&self) -> Option<crate::jobs::Route> {
        crate::jobs::Route::of(&self.locations, None)
    }
    fn set_undo(&mut self, recorder: UndoRecorder) {
        self.undo = Some(recorder);
    }
    fn locations(&self) -> Option<Vec<Location>> {
        Some(self.locations.clone())
    }

    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, VfsError> {
        let mut parents: Vec<Location> = Vec::new();
        for location in &self.locations {
            if let Some(parent) = crate::parent_location(location)
                && !parents.contains(&parent)
            {
                ctx.registry
                    .check(FsOperation::CreateDir, &[], Some(&parent))
                    .map_err(VfsError::Denied)?;
                parents.push(parent);
            }
        }
        Ok(Plan {
            files: self.locations.len() as u64,
            bytes: 0,
        })
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let mut errors = Vec::new();
        if let Some(base) = &self.base
            && ctx
                .registry
                .resolve(base)
                .stat_with_cancel(base, &ctx.cancel)
                .is_err_and(|error| error.is_not_found())
        {
            return Outcome::Partial {
                errors: vec![JobError {
                    location: base.clone(),
                    // Translators: shown when a new folder was asked for in a
                    // folder that has been deleted or renamed meanwhile.
                    message: crate::i18n::gettext("this folder no longer exists").into(),
                }],
                skipped: Vec::new(),
                links: crate::jobs::LeftOutLinks::default(),
            };
        }
        for (index, location) in self.locations.iter().enumerate() {
            if ctx.cancel.is_cancelled() {
                return Outcome::Cancelled;
            }
            ctx.wait_if_paused();
            let name = source_name(location);
            let valid = crate::parent_location(location).map_or(Ok(()), |parent| {
                policy::check_name(&name, &ctx.registry.info(&parent))
            });
            if let Err(denial) = valid {
                errors.push(JobError {
                    location: location.clone(),
                    message: denial.reason.into(),
                });
                continue;
            }
            // An encrypted archive may need its password.
            let vfs = ctx.registry.resolve(location);
            let attributes = self.like.as_ref().and_then(|(sources, options)| {
                Some(FolderAttributes::of_source(
                    ctx,
                    sources.get(index)?,
                    options,
                ))
            });
            let missing = missing_folders(ctx, location);
            match ctx.with_archive_password(|| match &attributes {
                Some(attributes) => attributes.create(vfs.as_ref(), location).map(|_| ()),
                None => vfs.create_dir(location),
            }) {
                Ok(()) => {
                    // Undo takes away all that was made and nothing that was
                    // there before.
                    if let (Some(recorder), Some(first)) = (&self.undo, missing.last()) {
                        recorder.created(ctx, Action::NewFolder, first);
                    }
                }
                Err(error) => {
                    // The folders made on the way go again, while empty.
                    for made in missing.iter().skip(1) {
                        remove_empty_folder(ctx, made);
                    }
                    errors.push(JobError {
                        location: location.clone(),
                        message: FailureText::of(&error),
                    });
                }
            }
        }
        if ctx.cancel.is_cancelled() {
            Outcome::Cancelled
        } else if errors.is_empty() {
            Outcome::Ok
        } else {
            Outcome::Partial {
                errors,
                skipped: Vec::new(),
                links: crate::jobs::LeftOutLinks::default(),
            }
        }
    }
}
