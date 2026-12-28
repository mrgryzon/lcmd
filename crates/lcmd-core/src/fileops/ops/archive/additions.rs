//! What [`super::AddToArchive`] puts into a ZIP or TAR archive: the sources
//! against the members the archive has, with the conflict question or policy
//! for each name that is taken.
//!
//! Everything is decided from one scan of the archive, before it is rewritten,
//! so no answer throws away work and "Abort" leaves the archive as it is. The
//! members are known by the paths the archive browser shows
//! ([`MemberNames`](crate::vfs::archive::member_names::MemberNames)); of a TAR
//! member stored more than once the last copy counts. Two sources of one name
//! are a conflict as well: the second meets the first.
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::i18n::gettext;
use crate::jobs::{Answer, ConflictOffers, ConflictPolicy, JobCtx, JobError};
use crate::location::ArchivePath;
use crate::ops::conflict::{Compared, rule_allows, same_size_and_time};
use crate::ops::transfer::{metadata_summary, metadata_text};
use crate::{EntryKind, Location, VfsError};

use super::SourceItem;
use super::names::{checked_name, safe_member};

/// What is at a path of the archive (or will be, once a source is added).
#[derive(Clone, Debug, Default)]
pub(super) struct Existing {
    pub(super) is_dir: bool,
    /// Unknown for folders.
    pub(super) size: Option<u64>,
    pub(super) modified: Option<SystemTime>,
    /// A regular file, whose size a hard link to it shows.
    pub(super) regular: bool,
    /// A new member of the same name does not take its place: a TAR member
    /// shown under another name than the one it is stored with.
    pub(super) fixed: bool,
    /// The index in [`Additions::items`] of a source added here.
    pub(super) added: Option<usize>,
}

impl Existing {
    fn compared(&self) -> Compared {
        Compared {
            is_dir: self.is_dir,
            size: self.size,
            modified: self.modified,
        }
    }
}

/// The members of an archive by the path the browser shows them at, with the
/// folders that only their names imply.
#[derive(Debug, Default)]
pub(super) struct Members(HashMap<PathBuf, Existing>);

impl Members {
    pub(super) fn get(&self, path: &Path) -> Option<&Existing> {
        self.0.get(path)
    }

    /// Records the member at `path`, in place of what was there.
    pub(super) fn insert(&mut self, path: PathBuf, member: Existing) {
        for folder in path.ancestors().skip(1) {
            if folder.as_os_str().is_empty() || self.0.contains_key(folder) {
                break;
            }
            self.0.insert(
                folder.to_path_buf(),
                Existing {
                    is_dir: true,
                    ..Existing::default()
                },
            );
        }
        if !path.as_os_str().is_empty() {
            self.0.insert(path, member);
        }
    }

    /// The first free `name (1).ext`, `name (2).ext`, … next to `path`, as a
    /// copy names it.
    fn free_name(&self, path: &Path) -> PathBuf {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let extension = path.extension().map_or_else(String::new, |extension| {
            format!(".{}", extension.to_string_lossy())
        });
        // One more than there are members: one of them is free.
        (1..=self.0.len() + 1)
            .map(|index| path.with_file_name(format!("{stem} ({index}){extension}")))
            .find(|candidate| !self.0.contains_key(candidate))
            .unwrap_or_else(|| path.to_path_buf())
    }
}

/// The outcome of the questions.
#[derive(Clone, Debug, Default)]
pub(super) struct Additions {
    /// What is written, by its full name in the archive. A folder that is there
    /// already is not among them: it is merged into and stays as it is.
    pub(super) items: Vec<SourceItem>,
    pub(super) skipped: Vec<Location>,
    pub(super) errors: Vec<JobError>,
}

/// What was decided about one source.
enum Decision {
    /// It is written here (over what is there).
    Write(PathBuf),
    /// A folder that is there already.
    Merge(PathBuf),
    Skip,
    Fail(String),
}

/// A folder of the sources whose entries are being placed.
struct Folder {
    path: PathBuf,
    name: String,
    /// Where it goes; `None`: left out with everything in it.
    target: Option<String>,
}

/// Places `items` (sources as [`super::pack::walk_sources`] lists them: each
/// folder right before what is in it) in the folder `directory` of `archive`,
/// which holds `members`.
pub(super) fn place(
    items: Vec<SourceItem>,
    directory: &Path,
    archive: &Path,
    mut members: Members,
    policy: ConflictPolicy,
    ctx: &JobCtx,
) -> Result<Additions, VfsError> {
    if policy == ConflictPolicy::SkipSame {
        ctx.skip_same_files();
    }
    let mut placer = Placer {
        archive,
        policy,
        always: None,
        ctx,
    };
    let mut additions: Vec<Option<SourceItem>> = Vec::new();
    let mut skipped = Vec::new();
    let mut errors = Vec::new();
    let mut folders: Vec<Folder> = Vec::new();
    for mut item in items {
        if ctx.cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        ctx.wait_if_paused();
        let below = |folder: &Folder| {
            item.path.starts_with(&folder.path)
                && item
                    .name
                    .strip_prefix(&folder.name)
                    .is_some_and(|rest| rest.starts_with('/'))
        };
        while folders.last().is_some_and(|folder| !below(folder)) {
            folders.pop();
        }
        let name = match folders.last() {
            Some(Folder { target: None, .. }) => continue,
            Some(Folder {
                name,
                target: Some(target),
                ..
            }) => PathBuf::from(format!("{target}{}", &item.name[name.len()..])),
            None => directory.join(&item.name),
        };
        let wanted = safe_member(&checked_name(&name)?)?;
        let is_dir = matches!(item.kind, EntryKind::Dir);
        let decision = placer.decide(&item, wanted, &members)?;
        let target = match &decision {
            Decision::Write(target) | Decision::Merge(target) => Some(checked_name(target)?),
            Decision::Skip | Decision::Fail(_) => None,
        };
        if is_dir {
            folders.push(Folder {
                path: item.path.clone(),
                name: item.name.clone(),
                target: target.clone(),
            });
        }
        match (decision, target) {
            (Decision::Write(path), Some(name)) => {
                let source = Existing {
                    added: Some(additions.len()),
                    ..new_member(&item)
                };
                if let Some(earlier) = members.get(&path).and_then(|existing| existing.added) {
                    additions[earlier] = None;
                }
                members.insert(path, source);
                item.name = name;
                additions.push(Some(item));
            }
            (Decision::Fail(message), _) => errors.push(JobError {
                location: Location::local(&item.path),
                message: message.into(),
            }),
            (Decision::Skip, _) => skipped.push(Location::local(&item.path)),
            (Decision::Merge(_) | Decision::Write(_), _) => {}
        }
    }
    Ok(Additions {
        items: additions.into_iter().flatten().collect(),
        skipped,
        errors,
    })
}

/// `item` as the member it becomes. Archives keep whole seconds, so that is
/// what its time is compared with: a file added before and not changed since is
/// not newer than its member.
fn new_member(item: &SourceItem) -> Existing {
    let seconds = item
        .modified
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    Existing {
        is_dir: matches!(item.kind, EntryKind::Dir),
        size: match &item.kind {
            EntryKind::File => Some(item.size),
            EntryKind::Symlink { target, .. } => Some(target.len() as u64),
            EntryKind::Dir | EntryKind::Special => None,
        },
        modified: Some(UNIX_EPOCH + Duration::from_secs(seconds)),
        ..Existing::default()
    }
}

struct Placer<'a> {
    archive: &'a Path,
    policy: ConflictPolicy,
    /// The answer to every further conflict ("Apply to all").
    always: Option<Answer>,
    ctx: &'a JobCtx,
}

impl Placer<'_> {
    fn decide(
        &mut self,
        item: &SourceItem,
        wanted: PathBuf,
        members: &Members,
    ) -> Result<Decision, VfsError> {
        let new = new_member(item);
        let mut target = wanted;
        while let Some(existing) = members.get(&target) {
            if new.is_dir && existing.is_dir {
                return Ok(Decision::Merge(target));
            }
            let answer = self.answer(item, &target, existing);
            match answer {
                Answer::Overwrite
                | Answer::OverwriteOlder
                | Answer::OverwriteSmaller
                | Answer::OverwriteLarger => {
                    if !rule_allows(&answer, &new.compared(), &existing.compared()) {
                        return Ok(Decision::Skip);
                    }
                    return Ok(if existing.is_dir {
                        // Translators: why a file could not be added to an archive.
                        Decision::Fail(gettext(
                            "the archive has a folder with this name, which a file cannot replace",
                        ))
                    } else if new.is_dir {
                        // Translators: why a folder could not be added to an archive.
                        Decision::Fail(gettext(
                            "the archive has a file with this name, which a folder cannot replace",
                        ))
                    } else if existing.fixed {
                        // Translators: why a file could not replace one in a TAR archive. The panel shows some members under changed names (for example when two would have the same).
                        Decision::Fail(gettext(
                            "the archive stores this file under another name than the one shown, so it cannot be replaced",
                        ))
                    } else {
                        Decision::Write(target)
                    });
                }
                // Given for folders only, which are merged above.
                Answer::Skip | Answer::Resume | Answer::SkipSame => return Ok(Decision::Skip),
                // Renaming the member that is there is not offered; as a policy
                // it renames the new one, as in Unpack.
                Answer::Rename(name) | Answer::RenameExisting(name) => {
                    if name.is_empty() {
                        target = members.free_name(&target);
                        continue;
                    }
                    let renamed = target.with_file_name(&name);
                    // `\` separates on Windows; the dialog takes none either.
                    if !super::super::is_single_component(OsStr::new(&name))
                        || name.contains('\\')
                        || checked_name(&renamed).is_err()
                    {
                        return Ok(Decision::Fail(gettext("Invalid conflict rename")));
                    }
                    // Taken as well: asked about in turn.
                    target = renamed;
                }
                Answer::Abort
                | Answer::Delete
                | Answer::CopyTargets
                | Answer::TargetOwner
                | Answer::OriginalOwner
                | Answer::ApplyToAll(_)
                | Answer::Retry
                | Answer::Password(_) => {
                    self.ctx.cancel.cancel();
                    return Err(VfsError::Cancelled);
                }
            }
        }
        Ok(Decision::Write(target))
    }

    /// The policy's, the remembered or the user's answer to `item` meeting
    /// `existing` at `target`.
    fn answer(&mut self, item: &SourceItem, target: &Path, existing: &Existing) -> Answer {
        if let Some(answer) = self.policy.answer().or_else(|| self.always.clone()) {
            return answer;
        }
        let source = Location::local(&item.path);
        let there = Location::Archive {
            container: Box::new(Location::local(self.archive)),
            inner: ArchivePath(target.to_path_buf()),
        };
        let new = new_member(item);
        let same = matches!(item.kind, EntryKind::File)
            && existing.regular
            && same_size_and_time(&new.compared(), &existing.compared(), || {
                self.ctx
                    .registry
                    .resolve(&there)
                    .info(&there)
                    .traits
                    .mtime_resolution
            });
        let answer = self.ctx.ask_conflict_offering(
            source.clone(),
            there,
            metadata_summary(&source, self.ctx),
            Some(metadata_text(
                existing.size,
                existing.modified,
                existing.is_dir,
            )),
            ConflictOffers {
                sizes: true,
                same: Some(same),
                ..ConflictOffers::default()
            },
        );
        let Answer::ApplyToAll(answer) = answer else {
            return answer;
        };
        // A name typed in is for this item only.
        if !matches!(&*answer, Answer::Rename(name) | Answer::RenameExisting(name) if !name.is_empty())
        {
            self.always = Some((*answer).clone());
        }
        *answer
    }
}
