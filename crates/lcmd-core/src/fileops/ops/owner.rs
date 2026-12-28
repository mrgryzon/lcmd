//! Whom the copies of an administrator job belong to.
//!
//! What the elevation helper makes belongs to root. A copy or an unpack in
//! administrator mode is to end with the owner of the target folder or with the
//! owner of the original, as the setting `file_ops.admin_copy_owner` or the
//! answer to one question per job ([`JobQuestion::CopyOwner`]) says; [`decide`]
//! settles that in the job's plan, before anything is written. A move keeps the
//! owner, without a question.
//!
//! Only what the job itself makes is given away: the helper refuses anything
//! else ([`HelperVfs::give`]). A folder that was there keeps its owner. An
//! original owner nobody knows (servers, archives that record none) leaves the
//! copy with root, as without this rule. A file system that refuses is reported
//! once for the job; the copies stay with root.
//!
//! The set-user-ID and set-group-ID bits of a file would let others run it as
//! its new owner: the helper keeps them only for the user or group the original
//! belonged to.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::i18n::{Fill, gettext};
use crate::jobs::{JobCtx, JobError, JobQuestion};
use crate::perms::accounts;
pub(crate) use crate::platform::elevate::helper::Owner;
use crate::platform::elevate::helper::{Given, HelperVfs};
use crate::property::{PropertyValue, keys as standard_keys};
use crate::vfs::PermissionModel;
use crate::vfs::archive::keys as archive_keys;
use crate::{AdminCopyOwner, Entry, EntryKind, Location, Vfs, VfsError};

/// Which owner the copies get.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyOwner {
    /// The one of the target folder.
    TargetFolder,
    /// The one of the original.
    Original,
}

/// A target folder of a job and its owner; none where the file system has none.
type Target = (PathBuf, Option<Owner>);

/// The owner of an original that is not that of the target folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Original {
    Of(Owner),
    /// Nobody knows: the copy would belong to root.
    Unknown,
}

/// The decision of one job in administrator mode.
pub(crate) struct Owners {
    helper: Arc<HelperVfs>,
    choice: CopyOwner,
    /// The target folders of the job.
    targets: Vec<Target>,
    /// Whether a refusal is told of: for a move it is not.
    reports: bool,
    refused: Mutex<Option<JobError>>,
}

/// What a job is about to write into a folder.
pub(crate) struct Written {
    /// Copied with all that is in them.
    pub(crate) sources: Vec<Location>,
    /// Folders that are only made anew.
    pub(crate) folders: Vec<Location>,
    pub(crate) target: Location,
}

impl Written {
    /// Copies of `sources` in `target`.
    pub(crate) fn new(sources: Vec<Location>, target: &Location) -> Self {
        Self {
            sources,
            folders: Vec::new(),
            target: target.clone(),
        }
    }
}

/// Decides whom the copies belong to, once per job, asking when the setting
/// says so and it makes a difference. Nothing outside administrator mode, and
/// for targets without owners.
///
/// # Errors
/// [`VfsError::Cancelled`] when the user cancels, which cancels the job.
pub(crate) fn decide(
    ctx: &JobCtx,
    written: &[Written],
    follow_links: bool,
) -> Result<(), VfsError> {
    let folders = written.iter().map(|written| &written.target);
    decide_with(ctx, folders, |targets| {
        for written in written {
            let Some(folder) = owner_of(targets, &written.target) else {
                continue;
            };
            if let Some(original) = other_owner(ctx, written, folder, follow_links)? {
                return asked(ctx, &written.target, folder, original);
            }
        }
        Ok(CopyOwner::Original)
    })
}

/// [`decide`] for the unpacking of `archive`, a file of this user's, into
/// `target`. Returns the owners the archive records for its members, when the
/// copies are to get them. Members it has no owner for (all of them in most
/// formats) belong to root then.
pub(crate) fn decide_for_archive(
    ctx: &JobCtx,
    archive: &Path,
    target: &Location,
    selected: impl Fn(&Path) -> bool,
) -> Result<HashMap<PathBuf, Owner>, VfsError> {
    let mut owners = None;
    decide_with(ctx, std::iter::once(target), |targets| {
        let Some(folder) = owner_of(targets, target) else {
            return Ok(CopyOwner::Original);
        };
        let found = owners.insert(of_members(ctx, archive));
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        let mut members = found
            .iter()
            .filter(|(member, _)| selected(member))
            .map(|(_, owner)| *owner)
            .peekable();
        let original = match members.peek() {
            Some(_) => members
                .find(|owner| owner.uid != folder.uid)
                .map(Original::Of),
            None => (folder.uid != 0).then_some(Original::Unknown),
        };
        match original {
            Some(original) => asked(ctx, target, folder, original),
            // Also for the folders an archive has no entry for.
            None => Ok(CopyOwner::TargetFolder),
        }
    })?;
    let original = matches!(
        ctx.owners.get(),
        Some(Some(Owners {
            choice: CopyOwner::Original,
            ..
        }))
    );
    Ok(match owners {
        _ if !original => HashMap::new(),
        Some(owners) => owners,
        None => of_members(ctx, archive),
    })
}

/// Lets what a move to `target` writes anew keep its owner.
pub(crate) fn keep_for_move(ctx: &JobCtx, target: &Location) {
    let _ = ctx.owners.get_or_init(|| {
        let helper = ctx.registry.elevation()?;
        // Undoing takes several moves, to other folders: everything is covered.
        let targets = targets(ctx, &helper, std::iter::once(target))?
            .into_iter()
            .map(|(_, owner)| (PathBuf::from("/"), owner))
            .collect();
        Some(Owners {
            helper,
            choice: CopyOwner::Original,
            targets,
            reports: false,
            refused: Mutex::default(),
        })
    });
}

/// Leaves what the job writes with the administrator (an archive that is
/// packed), unless it was decided before.
pub(crate) fn leave(ctx: &JobCtx) {
    let _ = ctx.owners.get_or_init(|| None);
}

/// Decides for a job that writes into `folders`; `ask` is called where the user
/// chose to be asked and has not answered for the batch.
fn decide_with<'a>(
    ctx: &JobCtx,
    folders: impl Iterator<Item = &'a Location>,
    ask: impl FnOnce(&[Target]) -> Result<CopyOwner, VfsError>,
) -> Result<(), VfsError> {
    if ctx.owners.get().is_some() {
        return Ok(());
    }
    let helper = ctx.registry.elevation();
    let targets = helper
        .as_ref()
        .and_then(|helper| targets(ctx, helper, folders));
    let owners = match (helper, targets) {
        (Some(helper), Some(targets)) => {
            let choice = match (helper.copy_owner(), ctx.batch_owner()) {
                (AdminCopyOwner::TargetFolder, _) => CopyOwner::TargetFolder,
                (AdminCopyOwner::Original, _) => CopyOwner::Original,
                (AdminCopyOwner::Ask, Some(choice)) => choice,
                (AdminCopyOwner::Ask, None) => ask(&targets)?,
            };
            Some(Owners {
                helper,
                choice,
                targets,
                reports: true,
                refused: Mutex::default(),
            })
        }
        _ => None,
    };
    let _ = ctx.owners.set(owners);
    Ok(())
}

/// The local ones of `folders` with their owners; `None` when none has one.
fn targets<'a>(
    ctx: &JobCtx,
    helper: &HelperVfs,
    folders: impl Iterator<Item = &'a Location>,
) -> Option<Vec<Target>> {
    let targets: Vec<_> = folders
        .filter_map(|folder| {
            let Location::Local(path) = folder else {
                return None;
            };
            let info = ctx.registry.info(folder);
            let owner = (info.traits.permissions == PermissionModel::Posix)
                .then(|| folder_owner(helper, path))
                .flatten();
            Some((path.clone(), owner))
        })
        .collect();
    targets
        .iter()
        .any(|(_, owner)| owner.is_some())
        .then_some(targets)
}

/// Asks whom the copies in `folder` are to belong to: its owner, or `original`.
fn asked(
    ctx: &JobCtx,
    folder: &Location,
    owner: Owner,
    original: Original,
) -> Result<CopyOwner, VfsError> {
    let question = JobQuestion::CopyOwner {
        folder: folder.clone(),
        folder_owner: account_text(owner.uid),
        original_owner: match original {
            Original::Of(owner) => Some(account_text(owner.uid)),
            Original::Unknown => None,
        },
    };
    ctx.ask_copy_owner(question).ok_or_else(|| {
        ctx.cancel.cancel();
        VfsError::Cancelled
    })
}

/// The user `uid` in words.
fn account_text(uid: u32) -> String {
    if uid == 0 {
        // Translators: whom a file belongs to: the user root of a Unix system. Used inside sentences such as "The folder belongs to {owner}".
        return gettext("the administrator (root)");
    }
    accounts::user_name(uid).unwrap_or_else(|| {
        // Translators: whom a file belongs to, when the system knows no name for it; {id} is the number of the user.
        gettext("user number {id}").fill(&[("id", &uid.to_string())])
    })
}

/// The owner of the folder `path`, or of the nearest one above it that is there
/// when it still has to be made. A link to a folder counts as the folder.
fn folder_owner(helper: &HelperVfs, path: &Path) -> Option<Owner> {
    path.ancestors().find_map(|folder| {
        // The dot makes it the folder a link leads to.
        let entry = helper.stat(&Location::Local(folder.join("."))).ok()?;
        entry.is_dir().then(|| of_attributes(&entry)).flatten()
    })
}

fn of_attributes(entry: &Entry) -> Option<Owner> {
    Some(Owner {
        uid: entry.attrs.uid?,
        gid: entry.attrs.gid?,
    })
}

/// The owner that is known of the item `entry` at `location`: what the local
/// file system says, or what its archive records. The numbers of a server mean
/// nothing here.
pub(crate) fn recorded(location: &Location, entry: &Entry) -> Option<Owner> {
    if matches!(location, Location::Remote { .. }) {
        return None;
    }
    of_attributes(entry).or_else(|| {
        // As tar does: by name where this system knows it, else by number.
        let id = |number: &str, name: &str, known: fn(&str) -> Option<u32>| {
            let named = match entry.property(name) {
                Some(PropertyValue::Text(name)) if name.parse::<u32>().is_err() => known(&name),
                _ => None,
            };
            named.or_else(|| match entry.property(number) {
                Some(PropertyValue::UInt(id)) => {
                    u32::try_from(id).ok().filter(|id| *id != u32::MAX)
                }
                _ => None,
            })
        };
        Some(Owner {
            uid: id(
                standard_keys::UNIX_UID,
                archive_keys::USER,
                accounts::user_id,
            )?,
            gid: id(
                standard_keys::UNIX_GID,
                archive_keys::GROUP,
                accounts::group_id,
            )?,
        })
    })
}

/// The owners an archive records for its members, by their paths. Empty when it
/// cannot be listed without asking.
pub(crate) fn of_members(ctx: &JobCtx, archive: &Path) -> HashMap<PathBuf, Owner> {
    let root = Location::Archive {
        container: Box::new(Location::local(archive)),
        inner: crate::location::ArchivePath(PathBuf::new()),
    };
    let vfs = ctx.registry.resolve(&root);
    let mut owners = HashMap::new();
    let mut pending = vec![root];
    while let Some(folder) = pending.pop() {
        if ctx.cancel.is_cancelled() {
            break;
        }
        let _ = vfs.read_dir(&folder, &ctx.cancel, &mut |entries| {
            for entry in entries {
                let Location::Archive { inner, .. } = &entry.location else {
                    continue;
                };
                if let Some(owner) = recorded(&entry.location, &entry) {
                    owners.insert(inner.0.clone(), owner);
                }
                if entry.kind == EntryKind::Dir {
                    pending.push(entry.location);
                }
            }
        });
    }
    owners
}

/// The first owner found in what is `written` that is not that of `folder`:
/// an item whose owner is not known would belong to root. The sources themselves are looked at before what is in them.
fn other_owner(
    ctx: &JobCtx,
    written: &Written,
    folder: Owner,
    follow_links: bool,
) -> Result<Option<Original>, VfsError> {
    let differs = |entry: &Entry| {
        let known = recorded(&entry.location, entry);
        (known.map_or(0, |owner| owner.uid) != folder.uid)
            .then(|| known.map_or(Original::Unknown, Original::Of))
    };
    let linked = |entry: &Entry| match (&entry.kind, &entry.location) {
        (EntryKind::Symlink { target, .. }, Location::Local(link)) if follow_links => {
            let target = Location::Local(link.parent()?.join(target));
            ctx.registry.resolve(&target).stat(&target).ok()
        }
        _ => None,
    };
    let mut pending = VecDeque::new();
    for (source, whole) in written
        .sources
        .iter()
        .map(|source| (source, true))
        .chain(written.folders.iter().map(|folder| (folder, false)))
    {
        // What is wrong with a source is the plan's and the run's to tell.
        let Ok(mut entry) = ctx.registry.resolve(source).stat(source) else {
            continue;
        };
        entry.location = source.clone();
        if let Some(other) = differs(&linked(&entry).unwrap_or_else(|| entry.clone())) {
            return Ok(Some(other));
        }
        if whole && entry.kind == EntryKind::Dir {
            pending.push_back(source.clone());
        }
    }
    while let Some(folder) = pending.pop_front() {
        let mut found = None;
        let _ = ctx
            .registry
            .resolve(&folder)
            .read_dir(&folder, &ctx.cancel, &mut |entries| {
                for entry in entries {
                    if found.is_some() {
                        return;
                    }
                    found = differs(linked(&entry).as_ref().unwrap_or(&entry));
                    if entry.kind == EntryKind::Dir {
                        pending.push_back(entry.location);
                    }
                }
            });
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

/// Something the job made, to be given to its owner.
pub(crate) struct Made<'a> {
    /// What it was made of.
    pub(crate) src: Option<&'a Location>,
    /// The owner known of that ([`recorded`]).
    pub(crate) recorded: Option<Owner>,
    /// The helper copied the file itself, and knows whose it was.
    pub(crate) by_helper: bool,
    /// The permission bits it is to have.
    pub(crate) mode: Option<u32>,
}

impl Owners {
    /// Gives `dst`, which the job made, its owner and its permission bits.
    ///
    /// # Errors
    /// The helper's, also when something else took the place of `dst`. That the
    /// file system refuses the owner is none.
    pub(crate) fn settle(
        &self,
        ctx: &JobCtx,
        dst: &Location,
        entry: &Made<'_>,
    ) -> Result<(), VfsError> {
        let given = match self.choice {
            CopyOwner::TargetFolder => owner_of(&self.targets, dst)
                .or_else(|| self.targets.iter().find_map(|(_, owner)| *owner))
                .map(Given::Owner),
            CopyOwner::Original
                if entry.by_helper && !entry.src.is_some_and(|src| ctx.is_staged(src)) =>
            {
                Some(Given::OfSource)
            }
            CopyOwner::Original => entry
                .src
                .and_then(|src| ctx.original_owner(src, entry.recorded))
                .map(Given::Owner),
        };
        // Unknown: it stays with root, and nothing may run as root for that.
        let given = given.unwrap_or(Given::Helper);
        if let Some(refused) = self.helper.give(dst, given, entry.mode)? {
            let mut first = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
            if self.reports && first.is_none() {
                *first = Some(JobError {
                    location: dst.clone(),
                    // Translators: a file or folder was copied with administrator rights, but the system refused to change whom it belongs to; {error} is the reason. Shown once, for the first such item.
                    message: gettext(
                        "copied, but its owner could not be changed (this may be so for other copies of this job too): {error}",
                    )
                    .fill(&[("error", &refused)]).into(),
                });
            }
        }
        Ok(())
    }

    /// Makes the folder `folder` and those above it that are missing, for the
    /// owner of the target folder when the copies get that one.
    pub(crate) fn make_missing(&self, ctx: &JobCtx, folder: &Location) -> Result<(), VfsError> {
        let Location::Local(path) = folder else {
            return Err(VfsError::Unsupported);
        };
        let mut missing = Vec::new();
        for folder in path.ancestors() {
            match self.helper.stat(&Location::local(folder)) {
                Err(error) if error.is_not_found() => missing.push(Location::local(folder)),
                _ => break,
            }
        }
        for folder in missing.iter().rev() {
            match self.helper.create_new_dir(folder, None) {
                Err(error) if error.is_already_exists() => continue,
                result => result?,
            }
            if self.choice == CopyOwner::TargetFolder {
                self.settle(
                    ctx,
                    folder,
                    &Made {
                        src: None,
                        recorded: None,
                        by_helper: false,
                        mode: None,
                    },
                )?;
            }
        }
        Ok(())
    }

    /// Whether something at `dst` has an owner to be given.
    pub(crate) fn covers(&self, dst: &Location) -> bool {
        matches!(dst, Location::Local(_))
            && match target_of(&self.targets, dst) {
                Some((_, owner)) => owner.is_some(),
                // A missing folder above the target, made on the way to it.
                None => self.targets.iter().any(
                    |(target, _)| matches!(dst, Location::Local(path) if target.starts_with(path)),
                ),
            }
    }

    /// The first refusal of the job, to be told once.
    pub(crate) fn take_refused(&self) -> Option<JobError> {
        self.refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

fn owner_of(targets: &[Target], at: &Location) -> Option<Owner> {
    target_of(targets, at).and_then(|(_, owner)| *owner)
}

/// The innermost of `targets` that holds `at`.
fn target_of<'a>(targets: &'a [Target], at: &Location) -> Option<&'a Target> {
    let Location::Local(path) = at else {
        return None;
    };
    targets
        .iter()
        .filter(|(target, _)| path.starts_with(target))
        .max_by_key(|(target, _)| target.components().count())
}
