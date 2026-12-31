//! Where Unpack writes a member when something is already there: the conflict
//! question or policy, and members of one archive that meet on a file system
//! that ignores case (NTFS, FAT, exFAT, an ext4 or tmpfs folder with case
//! folding).
//!
//! What is there is always looked up on the target itself, so a member that
//! lands on a file this same unpack wrote under another spelling (`A.txt` after
//! `a.txt`) is a conflict like any file that was there before. A file against a
//! folder of the same unpack (`a` and `A/x`), and a member beneath a link the
//! unpack made (`A` and `a/x`), cannot both be unpacked: that member fails, the
//! others go on. The same obstacle left by someone else still refuses the
//! unpack ([`ensure_safe_parent`], [`MadeFolders::add`]).
use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::ffi::OsStr;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::i18n::gettext;
use crate::jobs::{Answer, ConflictPolicy, FailureText, JobCtx, JobError};
use crate::location::ArchivePath;
use crate::names::{Placed, Placing};
use crate::{Location, VfsError};

use super::super::conflict::{Compared, same_size_and_time};
use super::super::transfer::{metadata_summary_with_vfs, metadata_text};
use super::extract::{ensure_safe_parent, source_is_newer_than_target};
use super::left_out::LinksLeftOut;
use super::made_folders::{MadeFolders, Stored};

/// How names that differ only in case are told apart in the target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Folding {
    /// As the file system does.
    #[default]
    Real,
    /// As a file system that ignores case, on one that does not.
    #[cfg(test)]
    Emulated,
}

impl Folding {
    /// Whether the existing folder `folder` ignores case.
    pub(super) fn folds(self, folder: &Path) -> bool {
        match self {
            Self::Real => folder_ignores_case(folder),
            #[cfg(test)]
            Self::Emulated => true,
        }
    }

    /// Whether names in `folder`, which need not exist yet, may be taken for
    /// one when they differ only in case: also when it cannot be tried.
    pub(super) fn may_fold(self, folder: &Path) -> bool {
        match self {
            Self::Real => folder
                .ancestors()
                .find(|folder| folder.is_dir())
                .and_then(probe_case)
                .unwrap_or(true),
            #[cfg(test)]
            Self::Emulated => true,
        }
    }
}

/// Whether `folder` ignores the case of names, tried with a file in it (on
/// Linux and Windows this is a property of each folder, not of the volume).
/// `false` when no file can be made there.
fn folder_ignores_case(folder: &Path) -> bool {
    probe_case(folder).unwrap_or(false)
}

/// Whether `folder` ignores case; `None` when no file can be made there.
fn probe_case(folder: &Path) -> Option<bool> {
    let probe = tempfile::Builder::new()
        .prefix("lcmd-case-")
        .tempfile_in(folder)
        .ok()?;
    let name = probe.path().file_name().and_then(OsStr::to_str)?;
    Some(fs::symlink_metadata(probe.path().with_file_name(name.to_uppercase())).is_ok())
}

/// `name` with its case folded: names that file systems ignoring case take for
/// one are equal here (but for rare characters, which each file system folds in
/// its own way: callers must not rely on two names being different).
fn fold_name(name: &OsStr) -> Vec<u8> {
    match name.to_str() {
        Some(name) => name
            .chars()
            .flat_map(char::to_uppercase)
            .flat_map(char::to_lowercase)
            .collect::<String>()
            .into_bytes(),
        None => name.as_encoded_bytes().to_ascii_lowercase(),
    }
}

/// The path `path` with every name folded ([`fold_name`]), separated by `/`.
pub fn fold_path(path: &Path) -> Vec<u8> {
    let mut folded = Vec::new();
    for component in path.components() {
        if let Component::Normal(name) = component {
            if !folded.is_empty() {
                folded.push(b'/');
            }
            folded.extend(fold_name(name));
        }
    }
    folded
}

fn fold_hash(path: &Path) -> u64 {
    let mut hasher = DefaultHasher::new();
    fold_path(path).hash(&mut hasher);
    hasher.finish()
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// Where a member is written.
#[derive(Clone, Debug)]
pub(super) struct Destination {
    path: PathBuf,
    /// Nothing was there, and nobody said that something may be replaced: what
    /// comes to be there meanwhile stays, and the member fails.
    pub(super) free: bool,
}

impl Destination {
    /// `path`, where a file or link may be replaced.
    pub(super) fn replacing(path: PathBuf) -> Self {
        Self { path, free: false }
    }

    pub(super) fn into_path(self) -> PathBuf {
        self.path
    }
}

impl std::ops::Deref for Destination {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

/// What the conflict question or policy decided about a member.
pub(super) enum Decision {
    /// It is written here.
    Write(Destination),
    /// It is left out and was reported as skipped.
    Skip(Refusal),
    /// It was reported as failed.
    Fail,
}

/// The member of an archive that meets something in the target folder: what the
/// conflict question says about it, and what the rule about times goes by.
#[derive(Clone, Copy, Debug)]
pub(super) struct Member<'a> {
    pub(super) archive: &'a Path,
    pub(super) path: &'a Path,
    /// `None` for a link.
    pub(super) size: Option<u64>,
    pub(super) modified: Option<SystemTime>,
}

impl Member<'_> {
    fn location(&self) -> Location {
        Location::Archive {
            container: Box::new(Location::local(self.archive)),
            inner: ArchivePath(self.path.to_path_buf()),
        }
    }
}

/// Whether the file at `destination` has the size and modification time of
/// `member`, within `resolution`, the one of the archive.
fn same_as_member(
    destination: &Path,
    member: &Member<'_>,
    resolution: impl FnOnce() -> Duration,
) -> bool {
    let Ok(there) = fs::symlink_metadata(destination) else {
        return false;
    };
    let compared = |size, modified| Compared {
        is_dir: false,
        size,
        modified,
    };
    there.is_file()
        && same_size_and_time(
            &compared(member.size, member.modified),
            &compared(Some(there.len()), there.modified().ok()),
            resolution,
        )
}

/// An answer that left a member out, and the path it was given for (which is
/// another one than the member's when it was renamed first).
#[derive(Clone, Debug)]
pub(super) struct Refusal {
    at: PathBuf,
    answer: Answer,
}

/// The conflicts of one unpack: its policy, an answer given for all of them,
/// what it wrote and the members that failed.
pub(super) struct Conflicts {
    policy: ConflictPolicy,
    folding: Folding,
    /// The answer to every further conflict ("Apply to all").
    always: Option<Answer>,
    /// The paths this unpack wrote and their folders, folded and hashed. Only
    /// decides whether an obstacle fails one member or the whole unpack.
    own: HashSet<u64>,
    /// The members that could not be unpacked.
    pub(super) errors: Vec<JobError>,
    /// The links that are not made, as they lead outside.
    pub(super) links: LinksLeftOut,
    /// Where the sparse files of a TAR would be, which are skipped.
    pub(super) sparse: HashSet<PathBuf>,
    /// The file system of the target folder, once looked up.
    info: Option<crate::FsInfo>,
    folders: MadeFolders,
    /// What was written for members without a time.
    pub(super) undated: HashSet<PathBuf>,
    /// The folder unpacked into, when a failure to write a member is asked
    /// about ([`Self::ask_about_writes`]); else it ends the job.
    asks_below: Option<PathBuf>,
}

impl Conflicts {
    pub(super) fn new(policy: ConflictPolicy, folding: Folding) -> Self {
        Self {
            policy,
            folding,
            always: None,
            own: HashSet::new(),
            errors: Vec::new(),
            links: LinksLeftOut::default(),
            sparse: HashSet::new(),
            info: None,
            folders: MadeFolders::default(),
            undated: HashSet::new(),
            asks_below: None,
        }
    }

    /// From now on a member that cannot be written below `root` is asked about
    /// (Skip, Retry, Cancel) as Copy asks.
    pub(super) fn ask_about_writes(&mut self, root: &Path) {
        self.asks_below = Some(root.to_path_buf());
    }

    /// What [`super::extract::write_extracted`] takes.
    pub(super) fn asks_below(&self) -> Option<&Path> {
        self.asks_below.as_deref()
    }

    pub(super) fn folding(&self) -> Folding {
        self.folding
    }

    /// Where `member` goes in `root`.
    pub(super) fn target(&self, root: &Path, member: &Path) -> PathBuf {
        match self.folding {
            Folding::Real => root.join(member),
            #[cfg(test)]
            Folding::Emulated => member
                .components()
                .fold(root.to_path_buf(), |folder, name| {
                    tests::existing_spelling(&folder.join(name))
                }),
        }
    }

    /// [`Self::target`] for a member, with the names the target file system
    /// refuses changed as the user says ([`JobCtx::place_name`]); `None`
    /// when the member, or a folder it is in, is left out (reported in
    /// `skipped`). A changed name is one plain component, so what is checked
    /// about the member's path holds for the result.
    pub(super) fn place(
        &mut self,
        root: &Path,
        member: &Path,
        archive: &Path,
        ctx: &JobCtx,
        skipped: &mut Vec<Location>,
    ) -> Result<Option<PathBuf>, VfsError> {
        let root_location = Location::local(root);
        let info = self
            .info
            .get_or_insert_with(|| ctx.registry.info(&root_location))
            .clone();
        let vfs = ctx.registry.resolve(&root_location);
        let mut placed = PathBuf::new();
        let mut inner = PathBuf::new();
        for component in member.components() {
            inner.push(component);
            let name = component.as_os_str();
            let natural = Location::local(self.target(root, &placed.join(name)));
            let decision = ctx.place_name(&Placing {
                src: &Location::Archive {
                    container: Box::new(Location::local(archive)),
                    inner: ArchivePath(inner.clone()),
                },
                dst: &natural,
                vfs: vfs.as_ref(),
                info: &info,
                // A later member of that name is renamed in its turn.
                sibling: &|_| false,
                refused: false,
            })?;
            match decision {
                Placed::Keep => placed.push(name),
                Placed::Renamed(Location::Local(renamed)) => {
                    placed.push(renamed.file_name().unwrap_or(name));
                }
                Placed::Renamed(_) | Placed::Skip(_) => {
                    skipped.push(Location::local(root.join(member)));
                    return Ok(None);
                }
            }
        }
        Ok(Some(self.target(root, &placed)))
    }

    fn sibling(&self, path: &Path, name: impl AsRef<OsStr>) -> PathBuf {
        let path = path.with_file_name(name);
        match self.folding {
            Folding::Real => path,
            #[cfg(test)]
            Folding::Emulated => tests::existing_spelling(&path),
        }
    }

    /// Remembers that this unpack wrote `path` (and made its folders).
    fn wrote(&mut self, path: &Path) {
        for path in path.ancestors() {
            if !self.own.insert(fold_hash(path)) {
                break;
            }
        }
    }

    fn is_own(&self, path: &Path) -> bool {
        self.own.contains(&fold_hash(path))
    }

    fn fail(&mut self, target: &Path, message: String) {
        self.errors.push(JobError {
            location: Location::local(target),
            message: message.into(),
        });
    }

    fn fail_folded(&mut self, target: &Path) {
        // Translators: why a member of an archive could not be unpacked. The
        // archive holds, for example, a file "a" and a folder "A", and the
        // target folder is on a file system that ignores upper and lower case.
        let message = gettext(
            "the archive also holds a file, folder or link whose name differs only in upper and lower case, which the target folder does not tell apart",
        );
        self.fail(target, message);
    }

    /// The external tool wrote no file for a member it listed.
    pub(super) fn not_extracted(&mut self, target: &Path) {
        // Translators: why a member of an archive could not be unpacked.
        let message = gettext("the archive tool did not unpack this member");
        self.fail(target, message);
    }

    /// The external tool wrote less of a member than it listed.
    pub(super) fn not_extracted_whole(&mut self, target: &Path) {
        // Translators: why a member of an archive could not be unpacked.
        let message = gettext("the archive tool did not unpack all of this member");
        self.fail(target, message);
    }

    /// [`ensure_safe_parent`] for a member: `false` (the member failed) when a
    /// file or link of this unpack is where one of its folders should be.
    pub(super) fn parent(&mut self, root: &Path, target: &Path) -> Result<bool, VfsError> {
        let Err(error) = ensure_safe_parent(root, target) else {
            return Ok(true);
        };
        let own_obstacle = target
            .ancestors()
            .skip(1)
            .take_while(|folder| *folder != root)
            .any(|folder| exists(folder) && !is_real_dir(folder) && self.is_own(folder));
        if !own_obstacle {
            return Err(error);
        }
        self.fail_folded(target);
        Ok(false)
    }

    /// Makes the folder `target` for a member, which gets what is `stored` of
    /// it at the end ([`Self::finish_folders`]). `false` (the member failed)
    /// when a file or link of this unpack is there.
    pub(super) fn directory(
        &mut self,
        target: &Path,
        stored: Option<Stored>,
    ) -> Result<bool, VfsError> {
        match self.folders.add(target, stored) {
            Ok(()) => {
                self.wrote(target);
                Ok(true)
            }
            Err(_) if exists(target) && self.is_own(target) => {
                self.fail_folded(target);
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    /// Gives the folders this unpack made their modes and times. Every unpacker
    /// ends with this, once its files and links are there.
    pub(super) fn finish_folders(&mut self) -> Result<(), VfsError> {
        self.folders.finish()
    }

    /// Notes whether what is written to `destination` has a time of its own.
    pub(super) fn dated(&mut self, destination: &Path, modified: Option<SystemTime>) {
        if modified.is_none() {
            self.undated.insert(destination.to_path_buf());
        } else {
            self.undated.remove(destination);
        }
    }

    /// Where a file or link meant for `target` is written: there, or elsewhere
    /// or not at all (`None`, reported in `skipped` or as failed) when
    /// something is there and the policy or the user says so.
    pub(super) fn destination(
        &mut self,
        target: &Path,
        member: &Member<'_>,
        ctx: &JobCtx,
        skipped: &mut Vec<Location>,
    ) -> Result<Option<Destination>, VfsError> {
        let decision = self.decide(target, member, None, ctx, skipped)?;
        Ok(match decision {
            Decision::Write(destination) => Some(destination),
            Decision::Skip(_) | Decision::Fail => None,
        })
    }

    /// Whether the file `destination` was written (`written`): `false`, and the
    /// member failed, when the user skipped it after an error or its name was
    /// free and is taken by now.
    pub(super) fn placed(
        &mut self,
        destination: &Destination,
        written: Result<Option<JobError>, VfsError>,
        ctx: &JobCtx,
    ) -> Result<bool, VfsError> {
        match written {
            Ok(Some(error)) => {
                self.undated.remove(&**destination);
                self.errors.push(error);
                ctx.item_done();
                Ok(false)
            }
            Err(error) if destination.free && error.is_already_exists() && exists(destination) => {
                self.undated.remove(&**destination);
                self.errors.push(JobError {
                    location: Location::local(&**destination),
                    message: FailureText::of(&error),
                });
                ctx.item_done();
                Ok(false)
            }
            written => written.map(|_| true),
        }
    }

    /// [`Self::destination`] for a member whose copy before this one was left
    /// out by `refusal`, if any: that answer is given again without asking (one
    /// about times can turn out otherwise for this copy).
    pub(super) fn decide(
        &mut self,
        target: &Path,
        member: &Member<'_>,
        refusal: Option<Refusal>,
        ctx: &JobCtx,
        skipped: &mut Vec<Location>,
    ) -> Result<Decision, VfsError> {
        let (mut destination, given) = refusal.map_or_else(
            || (target.to_path_buf(), None),
            |refusal| (refusal.at, Some(refusal.answer)),
        );
        // Said for every conflict, so also for one that comes up late.
        let mut replace = matches!(
            given
                .clone()
                .or_else(|| self.policy.answer())
                .or_else(|| self.always.clone())
                .or_else(|| ctx.batch_conflict()),
            Some(Answer::Overwrite)
        );
        while exists(&destination) {
            let preset = given.clone().or_else(|| self.policy.answer());
            let automatic = preset.is_some();
            let answer = preset
                .or_else(|| self.always.clone())
                .or_else(|| ctx.batch_conflict())
                .unwrap_or_else(|| {
                    let there = Location::local(&destination);
                    let about = metadata_summary_with_vfs(&there, &crate::LocalVfs);
                    let source = member.location();
                    let same = same_as_member(&destination, member, || {
                        ctx.registry
                            .resolve(&source)
                            .info(&source)
                            .traits
                            .mtime_resolution
                    });
                    ctx.ask_conflict_comparing(
                        source,
                        there,
                        Some(metadata_text(member.size, member.modified, false)),
                        about,
                        same,
                    )
                });
            let answer = match answer {
                Answer::ApplyToAll(answer) => {
                    // A name typed in is for this member only.
                    if !matches!(&*answer, Answer::Rename(name) | Answer::RenameExisting(name) if !name.is_empty())
                    {
                        self.always = Some((*answer).clone());
                        ctx.remember_batch_conflict(&answer);
                    }
                    *answer
                }
                answer => answer,
            };
            match answer {
                Answer::Overwrite => {
                    replace = true;
                    break;
                }
                Answer::OverwriteOlder
                    if source_is_newer_than_target(&destination, member.modified) =>
                {
                    replace = true;
                    break;
                }
                answer @ (Answer::Skip
                | Answer::SkipSame
                | Answer::OverwriteOlder
                | Answer::OverwriteSmaller
                | Answer::OverwriteLarger
                | Answer::Resume) => {
                    skipped.push(Location::local(target));
                    return Ok(Decision::Skip(Refusal {
                        at: destination,
                        answer,
                    }));
                }
                Answer::Rename(name) | Answer::RenameExisting(name) if name.is_empty() => {
                    destination = self.free_name(&destination, !automatic);
                }
                Answer::Rename(name) | Answer::RenameExisting(name) => {
                    if !super::super::is_single_component(OsStr::new(&name)) {
                        self.fail(target, gettext("Invalid conflict rename"));
                        return Ok(Decision::Fail);
                    }
                    // Taken as well: asked about in turn.
                    destination = self.sibling(&destination, name);
                }
                Answer::Abort
                | Answer::Delete
                | Answer::CopyTargets
                | Answer::TargetOwner
                | Answer::OriginalOwner
                | Answer::ApplyToAll(_)
                | Answer::Retry
                | Answer::Password(_) => return Err(VfsError::Cancelled),
            }
        }
        if is_real_dir(&destination) && self.is_own(&destination) {
            self.fail_folded(target);
            return Ok(Decision::Fail);
        }
        self.folders.add_parents(&destination)?;
        // For the undo journal: what is written over now is replaced.
        if replace && exists(&destination) {
            ctx.replaced(&Location::local(&destination));
        }
        self.wrote(&destination);
        self.dated(&destination, member.modified);
        Ok(Decision::Write(Destination {
            path: destination,
            free: !replace,
        }))
    }

    /// A free name next to `path`: `name (copy).ext` if `copy`, else (or when
    /// that is taken) the first free `name (1).ext`, `name (2).ext`, ….
    fn free_name(&self, path: &Path, copy: bool) -> PathBuf {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let extension = path.extension().map_or_else(String::new, |extension| {
            format!(".{}", extension.to_string_lossy())
        });
        let numbered = (1_u64..).map(|index| format!("{stem} ({index}){extension}"));
        copy.then(|| format!("{stem} (copy){extension}"))
            .into_iter()
            .chain(numbered)
            .map(|name| self.sibling(path, name))
            .find(|candidate| !exists(candidate))
            .unwrap_or_else(|| path.to_path_buf())
    }
}

#[cfg(test)]
#[path = "conflicts_tests.rs"]
pub(super) mod tests;
