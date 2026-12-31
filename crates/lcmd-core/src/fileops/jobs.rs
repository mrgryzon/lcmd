use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

pub use crate::fileops::failure_text::FailureText;
use crate::names::{NamePolicy, Names};
use crate::ops::owner::{CopyOwner, Owner, Owners};
use crate::platform::cannot_recycle::CannotRecycle;
use crate::{CancelToken, Location, PlatformServices, VfsRegistry};

pub use super::left_out_links::{LeftOutLinks, MAX_LISTED_LINKS};
use crate::i18n::Fill as _;

pub type JobId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteMode {
    Permanent,
    Trash,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    Copy,
    Move,
    Delete {
        mode: DeleteMode,
    },
    Mkdir,
    Rename,
    /// Renaming many items at once ([`crate::rename::MultiRename`]).
    MultiRename,
    /// Symbolic or hard links ([`crate::ops::Link`]).
    Link,
    Pack,
    Unpack,
    TestArchive,
    /// Permissions, owner, group, times or attributes ([`crate::perms::ChangeAttributes`]).
    ChangeAttributes,
    /// Creating or verifying checksum files ([`crate::checksum`]).
    Checksum,
    /// Looking for duplicate files ([`crate::duplicates`]).
    Duplicates,
    /// Moving trash items back to where they were deleted from ([`crate::ops::Restore`]).
    Restore,
    /// Cutting a file into parts ([`crate::split::SplitFile`]).
    Split,
    /// Joining parts into a file ([`crate::split::JoinFiles`]).
    Join,
    /// Reversing a recorded operation ([`crate::undo::Undo`]).
    Undo,
    /// Encoding files as text ([`crate::coding::EncodeFiles`]).
    Encode,
    /// Decoding encoded files ([`crate::coding::DecodeFiles`]).
    Decode,
    /// A command of a plugin ([`crate::plugin_command::PluginCommandRun`]).
    PluginCommand,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobError {
    pub location: Location,
    pub message: FailureText,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    NoMatches,
    Failed(FailureText),
    Cancelled,
    Partial {
        errors: Vec<JobError>,
        skipped: Vec<Location>,
        /// The unsafe links of an archive that were not made.
        links: LeftOutLinks,
    },
}

impl Outcome {
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Ok)
    }

    pub fn from_results(errors: Vec<JobError>, skipped: Vec<Location>) -> Self {
        if errors.is_empty() && skipped.is_empty() {
            Self::Ok
        } else {
            Self::Partial {
                errors,
                skipped,
                links: LeftOutLinks::default(),
            }
        }
    }

    /// This outcome of unpacking the copy `from` of the archive `to`: the links
    /// left out are those of `to`.
    #[must_use]
    pub(crate) fn with_links_of(mut self, from: &Location, to: &Location) -> Self {
        if let Self::Partial { links, .. } = &mut self {
            *links = std::mem::take(links).of_archive(from, to);
        }
        self
    }

    /// This outcome of a job that worked at `from` for `to`: what it reports
    /// there, or in the archive `from`, is named at `to`.
    #[must_use]
    pub(crate) fn with_locations_of(
        mut self,
        from: &std::path::Path,
        to: &std::path::Path,
    ) -> Self {
        fn rename(location: &mut Location, from: &std::path::Path, to: &std::path::Path) {
            match location {
                Location::Local(path) => {
                    if path == from {
                        *path = to.to_path_buf();
                    } else if let Ok(below) = path.strip_prefix(from) {
                        *path = to.join(below);
                    }
                }
                Location::Archive { container, .. } => rename(container, from, to),
                _ => {}
            }
        }
        if let Self::Partial {
            errors, skipped, ..
        } = &mut self
        {
            errors
                .iter_mut()
                .map(|error| &mut error.location)
                .chain(skipped)
                .for_each(|location| rename(location, from, to));
        }
        self
    }

    /// This outcome of a job that also left out `links`: not a success.
    #[must_use]
    pub fn with_links(self, left_out: LeftOutLinks) -> Self {
        if left_out.is_empty() {
            return self;
        }
        match self {
            Self::Ok | Self::NoMatches => Self::Partial {
                errors: Vec::new(),
                skipped: Vec::new(),
                links: left_out,
            },
            Self::Partial {
                errors,
                skipped,
                mut links,
            } => {
                links.append(left_out);
                Self::Partial {
                    errors,
                    skipped,
                    links,
                }
            }
            other @ (Self::Failed(_) | Self::Cancelled) => other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictPolicy {
    Ask,
    Overwrite,
    Skip,
    OverwriteOlder,
    /// Replace a file only when it is smaller than the source; else skip it.
    OverwriteSmaller,
    /// Replace a file only when it is larger than the source; else skip it.
    OverwriteLarger,
    RenameNew,
    AutoRename,
    /// Rename the file that is already there (`name (2).ext`) and write the
    /// new one under the original name.
    RenameExisting,
    /// Skip a file of the same size and modification time, and ask about the
    /// others ([`Answer::SkipSame`]).
    SkipSame,
}

impl ConflictPolicy {
    pub fn parse(value: &str) -> Self {
        match value.to_ascii_lowercase().as_str() {
            // "replace" and "rename" are the values Preferences writes.
            "overwrite" | "replace" => Self::Overwrite,
            "skip" => Self::Skip,
            "overwriteolder" | "overwrite_older" | "overwrite-old" => Self::OverwriteOlder,
            "overwritesmaller" | "overwrite_smaller" | "overwrite-smaller" => {
                Self::OverwriteSmaller
            }
            "overwritelarger" | "overwrite_larger" | "overwrite-larger" => Self::OverwriteLarger,
            "renameexisting" | "rename_existing" | "rename-existing" => Self::RenameExisting,
            "skipsame" | "skip_same" | "skip-same" => Self::SkipSame,
            "renamenew" | "rename_new" | "rename-new" => Self::RenameNew,
            "autorename" | "auto_rename" | "auto-rename" | "rename" => Self::AutoRename,
            _ => Self::Ask,
        }
    }

    /// The answer this policy gives to every conflict; `None` for [`Self::Ask`]
    /// and for [`Self::SkipSame`], which asks about the files that differ (a
    /// job with that policy calls [`JobCtx::skip_same_files`]).
    /// For a job that offers only the basic answers see [`Answer::plain`].
    #[must_use]
    pub fn answer(self) -> Option<Answer> {
        Some(match self {
            Self::Ask | Self::SkipSame => return None,
            Self::Overwrite => Answer::Overwrite,
            Self::Skip => Answer::Skip,
            Self::OverwriteOlder => Answer::OverwriteOlder,
            Self::OverwriteSmaller => Answer::OverwriteSmaller,
            Self::OverwriteLarger => Answer::OverwriteLarger,
            Self::RenameNew | Self::AutoRename => Answer::Rename(String::new()),
            Self::RenameExisting => Answer::RenameExisting(String::new()),
        })
    }
}

/// What the job is doing right now. Only `Transferring` can report byte
/// progress; the other phases block on the destination (or re-read data) with
/// no feedback, so the UI shows them as indeterminate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JobPhase {
    #[default]
    Transferring,
    /// Flushing, syncing or closing the destination so the data is committed.
    Finishing,
    /// Re-reading source and destination to compare them.
    Verifying,
    /// Walking folders to find the files a search will look at (no byte totals yet).
    Listing,
    /// Removing a folder with everything in it (one call of the backend, so no
    /// per-file progress of its own): `files_done` counts the entries removed so
    /// far, with no total.
    Removing,
    /// A command of a plugin runs: `bytes_done` of `bytes_total` is how far it
    /// says it is (no total: it does not say), `note` what it says.
    Command,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobProgress {
    pub phase: JobPhase,
    /// Destination the phase applies to while not `Transferring`.
    pub phase_target: Option<Location>,
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current: Option<Location>,
    pub current_bytes_done: u64,
    pub current_bytes_total: u64,
    pub speed_bps: u64,
    pub eta: Option<Duration>,
    /// How many entries got another name because the destination refused
    /// theirs ([`JobQuestion::InvalidName`]).
    pub renamed: u64,
    /// How many items a delete to the trash deleted for good, as the user
    /// answered [`JobQuestion::NotRecyclable`].
    pub erased: u64,
    /// How many items a move has moved (told at its end): top-level ones, or
    /// files with a mask.
    pub moved: u64,
    /// What a plugin says it is doing ([`JobPhase::Command`]); safe to show.
    pub note: Option<String>,
}

/// What a [`JobQuestion::VolumePassword`] unlocks: how the question names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Locked {
    /// An encrypted volume (LUKS, `BitLocker`) or disk image.
    Volume,
    /// An encrypted folder of a file system (fscrypt).
    Folder,
}

/// Why what is at a destination cannot be replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// A file, or a link, onto a folder.
    FileOverFolder,
    /// A folder onto what is not one.
    FolderOverFile,
    /// The item itself, or something else the job copies.
    Itself,
    /// A folder of the trash onto a folder: the trash does not show its
    /// files, so they are not merged.
    TrashedFolder,
}

/// The answers of the "already exists" question that a job offers besides
/// Skip, Overwrite, Overwrite if newer and Rename (which every job carries out).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConflictOffers {
    /// Both sides are folders: they are merged, and a conditional answer
    /// decides for what is inside.
    pub folders: bool,
    /// [`Answer::OverwriteSmaller`] and [`Answer::OverwriteLarger`].
    pub sizes: bool,
    /// [`Answer::RenameExisting`].
    pub rename_existing: bool,
    /// [`Answer::Resume`]: the target is a file smaller than the source, on a
    /// file system that can append.
    pub resume: bool,
    /// The job carries out [`Answer::SkipSame`]: `true` when both are files of
    /// the same size and modification time.
    pub same: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobQuestion {
    Conflict {
        src: Location,
        dst: Location,
        src_meta: Option<String>,
        dst_meta: Option<String>,
        /// The answers beyond the basic ones that this job can carry out.
        offers: ConflictOffers,
    },
    /// The name an item of a copy, a move or a restore from the trash goes to
    /// is taken by something it can neither replace nor be merged into
    /// (`why`). Answered with [`Answer::Skip`], [`Answer::Rename`],
    /// [`Answer::RenameExisting`] (not for [`Blocked::Itself`]) or `Abort`;
    /// in a copy or move, inside [`Answer::ApplyToAll`] the choice holds for
    /// every later item blocked for the same reason.
    NameTaken {
        src: Location,
        dst: Location,
        src_meta: Option<String>,
        dst_meta: Option<String>,
        why: Blocked,
    },
    /// The destination cannot hold the name of `dst` (`reason` says why), met
    /// by a copy, move, unpack or restore of `src`. Answered with
    /// [`Answer::Rename`] (the new name; empty: `proposal`, a free name that
    /// `rules` take), [`Answer::Skip`] or `Abort`; inside
    /// [`Answer::ApplyToAll`] every further refused name is renamed
    /// automatically (or skipped) without asking.
    InvalidName {
        src: Location,
        dst: Location,
        reason: String,
        proposal: String,
        rules: crate::vfs::NameRules,
    },
    /// The user chose [`Answer::Resume`] but `dst` is not a partial copy of
    /// `src` (the last bytes it holds differ from the same range of the
    /// source). Answered with [`Answer::Overwrite`], `Skip` or `Abort`; inside
    /// [`Answer::ApplyToAll`] the choice holds for the rest of the job.
    NotPartialCopy { src: Location, dst: Location },
    Error {
        loc: Location,
        err: String,
        /// A plain sentence for `err` ([`crate::plain_error`]): then `err` is
        /// the technical text, shown on request.
        summary: Option<String>,
        can_retry: bool,
    },
    /// The encrypted archive `archive` needs its password; `wrong` when the last one
    /// was refused. Answered with [`Answer::Password`] (or `Abort`, which cancels the
    /// job). The UI checks the password before answering (see
    /// [`crate::vfs::archive::ArchiveVfs::check_password`]).
    /// With `can_skip` (several archives are worked through), also answered
    /// with [`Answer::Skip`] (leave this archive out), which inside
    /// [`Answer::ApplyToAll`] leaves out every locked one of the batch.
    Password {
        archive: Location,
        wrong: bool,
        can_skip: bool,
    },
    /// Like [`JobQuestion::Password`], for an encrypted volume, disk image or
    /// folder that the job may leave out: the dialog also offers to skip it
    /// ("Skip this volume", "Skip this folder" for a [`Locked::Folder`]),
    /// answered with [`Answer::Skip`] ([`JobCtx::volume_password`],
    /// [`JobCtx::folder_password`]); inside [`Answer::ApplyToAll`] every other
    /// locked one is skipped too.
    VolumePassword {
        archive: Location,
        wrong: bool,
        kind: Locked,
    },
    /// The folder `loc` to delete holds read-only folders of the user. Answered with
    /// [`Answer::Delete`] (make them writable and delete them), `Skip` (leave the
    /// folder) or `Abort`; inside [`Answer::ApplyToAll`] the choice holds for the
    /// rest of the job ([`JobCtx::resolve_read_only`]).
    ReadOnlyFolders { loc: Location },
    /// The destination `destination` of a copy or move has less free space than
    /// the job needs (`needed`, `available` in bytes; both approximate: files
    /// that will be overwritten, block sizes and compression are not counted).
    /// `moving` for a move between file systems. Answered with [`Answer::Retry`]
    /// (go on anyway) or `Abort` ([`JobCtx::ask_not_enough_space`]).
    NotEnoughSpace {
        destination: Location,
        needed: u64,
        available: u64,
        moving: bool,
    },
    /// Files the destination file system cannot store because of their size
    /// (FAT: 4 GiB or more). `files` names the first of them, `count` is how
    /// many there are, `reason` says why ("FAT file systems cannot store files
    /// larger than 4 GiB"). Answered with [`Answer::Skip`] (carry out the job
    /// without those files) or `Abort` ([`JobCtx::ask_files_too_large`]).
    FilesTooLarge {
        destination: Location,
        files: Vec<Location>,
        count: usize,
        reason: String,
        moving: bool,
    },
    /// The file `file` is encrypted with EFS (an NTFS volume of a disk
    /// image) for `users` (empty: it names none), and no certificate given
    /// in this session fits; `again` when the user just gave one that does
    /// not fit either. The UI loads a certificate (with its private key)
    /// into [`crate::vfs::archive::ArchiveVfs::certificates`] and answers
    /// [`Answer::Retry`]; [`Answer::Skip`] skips this and every later such
    /// file of the job; `Abort` cancels the job
    /// ([`JobCtx::efs_certificate`]).
    Certificate {
        file: Location,
        users: Vec<String>,
        again: bool,
    },
    /// The symbolic link `link` cannot be recreated in the destination (a network
    /// place, cloud storage, an archive, FAT or exFAT hold no links). Answered
    /// with [`Answer::CopyTargets`] (copy what the link points to), `Skip` (leave
    /// the link out) or `Abort`; inside [`Answer::ApplyToAll`] the choice holds
    /// for the rest of the job ([`JobCtx::resolve_links`]).
    LinksNotStored { link: Location },
    /// The Recycle Bin does not take `count` of the items to delete, all for the
    /// same `reason`; `files` names the first of them. Asked once per reason, after
    /// the others are in the Recycle Bin. Answered with [`Answer::Delete`] (delete
    /// all of them for good), `Skip` (leave all) or `Abort`
    /// ([`JobCtx::ask_not_recyclable`]).
    NotRecyclable {
        files: Vec<Location>,
        count: usize,
        reason: CannotRecycle,
    },
    /// Whom the copies belong to that a job in administrator mode is about to
    /// write into `folder`, asked once per job when the owners are not the same
    /// ones. `folder_owner` and `original_owner` are in words; an original owner
    /// nobody knows (`None`) means that such copies belong to root. Answered with
    /// [`Answer::TargetOwner`], [`Answer::OriginalOwner`] or `Abort`.
    CopyOwner {
        folder: Location,
        folder_owner: String,
        original_owner: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Overwrite,
    OverwriteOlder,
    /// Overwrite only when the target is smaller than the source.
    OverwriteSmaller,
    /// Overwrite only when the target is larger than the source.
    OverwriteLarger,
    Skip,
    /// Skip a file of the same size and modification time (the contents are
    /// not read) and ask about one that differs; a folder onto a folder is
    /// merged and this holds for what is inside. Inside
    /// [`Answer::ApplyToAll`], identical files are skipped from then on and
    /// those that differ are still asked about.
    SkipSame,
    /// Give the new file another name (empty: automatic).
    Rename(String),
    /// Give the file that is already there another name (empty: automatic)
    /// and write the new one under the original name.
    RenameExisting(String),
    /// Keep the bytes of the target and copy the rest of the source after
    /// them (a copy that stopped part-way).
    Resume,
    Retry,
    Abort,
    /// Delete what needs permissions changed first ([`JobQuestion::ReadOnlyFolders`]).
    Delete,
    /// Copy what a symbolic link points to instead of the link
    /// ([`JobQuestion::LinksNotStored`]).
    CopyTargets,
    /// The copies get the owner of the target folder ([`JobQuestion::CopyOwner`]).
    TargetOwner,
    /// The copies keep the owner of the original ([`JobQuestion::CopyOwner`]).
    OriginalOwner,
    ApplyToAll(Box<Answer>),
    /// The password asked for by [`JobQuestion::Password`] (redacted in `Debug`).
    Password(crate::Password),
}

impl Answer {
    /// The answer as a job that offers only the basic ones (links, split
    /// parts, unpacking, restoring from the trash) carries it out: the size
    /// rules and resuming do not apply there and keep what is already there
    /// (skip); renaming the existing file renames the new one instead.
    #[must_use]
    pub fn plain(self) -> Self {
        match self {
            Self::OverwriteSmaller | Self::OverwriteLarger | Self::Resume | Self::SkipSame => {
                Self::Skip
            }
            Self::RenameExisting(name) => Self::Rename(name),
            other => other,
        }
    }
}

#[derive(Clone, Debug)]
pub enum JobEvent {
    State {
        id: JobId,
        state: JobState,
    },
    Progress {
        id: JobId,
        progress: JobProgress,
    },
    Question {
        id: JobId,
        question: JobQuestion,
        reply: mpsc::Sender<Answer>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobState {
    /// Another job is ahead of it: all slots are taken, or one that runs works
    /// on the same paths.
    Queued,
    /// Its turn has come; it finds out which paths to reserve.
    Preparing,
    Scanning,
    Running,
    Paused,
    WaitingForUser,
    Finished(Outcome),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub files: u64,
    pub bytes: u64,
}

/// What a job works on: its first item, how many there are and where they go
/// (the trash as [`crate::trash::root`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub source: Location,
    pub items: u64,
    pub destination: Option<Location>,
}

impl Route {
    /// The route of `sources`; `None` when there are none.
    #[must_use]
    pub fn of(sources: &[Location], destination: Option<Location>) -> Option<Self> {
        Some(Self {
            source: sources.first()?.clone(),
            items: sources.len() as u64,
            destination,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseState {
    Running,
    Paused,
}

#[derive(Clone, Default)]
pub struct PauseControl {
    state: Arc<(Mutex<bool>, Condvar)>,
}

fn poison_safe_lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn poison_safe_wait<'a, T>(condvar: &Condvar, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
    condvar
        .wait(guard)
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl PauseControl {
    pub fn pause(&self) {
        *poison_safe_lock(&self.state.0) = true;
    }

    pub fn resume(&self) {
        let (lock, condvar) = &*self.state;
        *poison_safe_lock(lock) = false;
        condvar.notify_all();
    }

    pub fn is_paused(&self) -> bool {
        *poison_safe_lock(&self.state.0)
    }

    pub fn wait(&self) {
        let (lock, condvar) = &*self.state;
        let mut paused = poison_safe_lock(lock);
        while *paused {
            paused = poison_safe_wait(condvar, paused);
        }
    }
}

pub struct PhaseGuard<'a> {
    ctx: &'a JobCtx,
}

impl Drop for PhaseGuard<'_> {
    fn drop(&mut self) {
        let mut progress = self.ctx.progress();
        progress.phase = JobPhase::Transferring;
        progress.phase_target = None;
        self.ctx.set_progress(progress);
    }
}

pub struct JobCtx {
    pub id: JobId,
    pub cancel: CancelToken,
    pub pause: PauseControl,
    pub registry: Arc<VfsRegistry>,
    pub platform: Arc<dyn PlatformServices>,
    pub conflict_policy: ConflictPolicy,
    event_tx: Arc<EventBus>,
    progress: Mutex<JobProgress>,
    started: Instant,
    started_bytes: u64,
    /// What the user chose with "Apply to all" in the job's questions; shared
    /// only by the jobs of one batch of archives.
    batch: JobBatch,
    /// The names changed because the destination refused them.
    names: Mutex<Names>,
    /// The archives a password of the batch was used on unasked.
    tried: Mutex<Vec<Location>>,
    /// The archive the job left out because it is locked.
    left_locked: Mutex<Option<Location>>,
    /// Encrypted volumes and images the user chose to skip (per job, so that
    /// the planning and the running phase do not ask twice).
    declined: Mutex<Vec<Location>>,
    /// Whether the user chose to skip the files encrypted with EFS (per
    /// job).
    efs_declined: std::sync::atomic::AtomicBool,
    /// What is left of the job's budget for naming blockers ([`BlockerBudget`]).
    blocker_budget: Mutex<BlockerBudget>,
    /// How far the count of finished items may go.
    counting: Mutex<Counting>,
    /// The user answered an error question with "abort".
    aborted: std::sync::atomic::AtomicBool,
    /// See [`JobCtx::report_despite_cancel`].
    report_despite_cancel: std::sync::atomic::AtomicBool,
    /// Temporary files the job made and could not remove yet.
    leftovers: Mutex<Vec<Location>>,
    /// Old files that were set aside and could not be put back: each with the
    /// name it had and the name it has now.
    set_aside: Mutex<Vec<(Location, Location)>>,
    /// Folders whose file system is synced when the job ends, because files
    /// were replaced there ([`crate::fileops::ops::replacing`]).
    to_sync: Mutex<Vec<PathBuf>>,
    /// The locations whose existing item the job replaced, for the undo journal.
    replaced: Mutex<Vec<Location>>,
    /// Folders the job works in that the user must not have to know about,
    /// and the user's own paths they stand for, the longest first (see
    /// [`JobCtx::show_as`]).
    shown_paths: Mutex<Vec<(PathBuf, PathBuf)>>,
    /// What the files the job copies now really are.
    pub(crate) staged: Option<Staged>,
    /// Whom the copies of a job in administrator mode belong to, once that is
    /// decided; `None` inside: nothing is done about it.
    pub(crate) owners: OnceLock<Option<Owners>>,
    /// The folders it writes into, as they were.
    pub(crate) target_folders: crate::fileops::ops::TargetFolders,
}

/// Members of an archive, unpacked into a staging folder that the user must
/// not have to know about, while the job copies them to where they belong.
pub(crate) struct Staged {
    pub(crate) folder: std::path::PathBuf,
    /// The archive they are from.
    pub(crate) archive: Location,
    /// The files the archive has no time for: theirs is that of the unpacking.
    pub(crate) undated: std::collections::HashSet<std::path::PathBuf>,
    /// The owners the archive records, by the paths of the members.
    pub(crate) owners: HashMap<std::path::PathBuf, Owner>,
}

impl Staged {
    /// The path of the member that `location` is.
    fn inner<'a>(&self, location: &'a Location) -> Option<&'a std::path::Path> {
        let Location::Local(path) = location else {
            return None;
        };
        path.strip_prefix(&self.folder).ok()
    }

    fn member(&self, location: &Location) -> Option<Location> {
        let inner = self.inner(location)?;
        Some(Location::Archive {
            container: Box::new(self.archive.clone()),
            inner: crate::location::ArchivePath(inner.to_path_buf()),
        })
    }
}

/// How often at most a finished item alone publishes the progress: the next
/// byte or file normally carries the count, so that many small or skipped
/// items do not add an event each.
const COUNT_EVERY: Duration = Duration::from_millis(100);

/// The bounds of [`JobProgress::files_done`] (see [`JobCtx::items_done`]).
#[derive(Debug, Default)]
struct Counting {
    /// The last count one operation of a batch may reach ([`JobCtx::limit_items`]).
    outer: Option<u64>,
    /// The last count the entries of the folder being copied may reach;
    /// `None`: they are not counted ([`JobCtx::count_entries_up_to`]).
    entries: Option<u64>,
    published: Option<Instant>,
}

/// The answers a job remembers from "Apply to all" ([`Answer::ApplyToAll`]); one
/// per kind of question, so that one choice never answers another question.
#[derive(Debug, Default)]
struct Remembered {
    /// The error question, per kind of error: skipping every "permission
    /// denied" says nothing about a full disk or a lost connection.
    error: Vec<(ErrorKind, ErrorPolicy)>,
    /// The question about read-only folders inside a folder to delete.
    read_only: Option<ReadOnlyAction>,
    /// The question about links the destination cannot hold.
    links: Option<LinkAction>,
    /// The question about a file that is not a partial copy: overwrite or not.
    not_partial: Option<bool>,
    /// The question about names the destination refuses.
    names: Option<NamePolicy>,
    /// The "already exists" question of the unpacks of one batch.
    conflict: Option<Answer>,
    /// Files of the same size and time are skipped without a question
    /// ([`Answer::SkipSame`] "to all", or the policy).
    skip_same: bool,
    /// While `skip_same`: the answer "to all" for the files that differ.
    differing: Option<Answer>,
    /// The question about the owner of the copies.
    owner: Option<CopyOwner>,
    /// The question about what cannot be replaced, per reason.
    blocked: Vec<(Blocked, Answer)>,
}

/// What the jobs started together over several archives (one batch for the
/// user) share: the answers given "to all", the passwords typed and the choice
/// to leave locked ones out. Every other job has a batch of its own.
#[derive(Clone, Debug, Default)]
pub struct JobBatch(Arc<BatchState>);

#[derive(Debug, Default)]
struct BatchState {
    remembered: Mutex<Remembered>,
    /// The passwords typed, newest last: tried on the next locked one.
    passwords: Mutex<Vec<crate::Password>>,
    /// The user chose to leave out every locked archive, volume and folder.
    skip_locked: std::sync::atomic::AtomicBool,
    /// Several archives: the archive password question offers to skip.
    several: bool,
}

impl JobBatch {
    /// The batch of jobs over several archives.
    #[must_use]
    pub fn of_archives() -> Self {
        Self(Arc::new(BatchState {
            several: true,
            ..BatchState::default()
        }))
    }

    fn remembered(&self) -> MutexGuard<'_, Remembered> {
        poison_safe_lock(&self.0.remembered)
    }

    fn skips_locked(&self) -> bool {
        self.0.skip_locked.load(Ordering::Relaxed)
    }

    fn skip_locked(&self) {
        self.0.skip_locked.store(true, Ordering::Relaxed);
    }

    fn typed(&self, password: &crate::Password) {
        let mut passwords = poison_safe_lock(&self.0.passwords);
        passwords.push(password.clone());
        // Each try can take a second or two of key derivation.
        if passwords.len() > MAX_TRIED_PASSWORDS {
            passwords.remove(0);
        }
    }
}

const MAX_TRIED_PASSWORDS: usize = 4;

/// What one kind of error is, for "apply to all errors".
#[derive(Clone, Debug, PartialEq, Eq)]
enum ErrorKind {
    NotFound,
    PermissionDenied,
    InvalidArchive,
    Denied(std::mem::Discriminant<crate::policy::DenialCode>),
    Io(std::io::ErrorKind, Option<i32>, Option<String>),
    /// Any other error of the file system, by its variant.
    Other(std::mem::Discriminant<crate::VfsError>),
    /// An entry that cannot be read through (a link to nothing, a loop).
    Message,
}

impl ErrorKind {
    fn of(error: &crate::VfsError) -> Self {
        use std::io::ErrorKind as Io;
        match error {
            crate::VfsError::NotFound(_) => Self::NotFound,
            crate::VfsError::PermissionDenied(_) => Self::PermissionDenied,
            crate::VfsError::InvalidArchive { .. } => Self::InvalidArchive,
            crate::VfsError::Denied(denial) => Self::Denied(std::mem::discriminant(&denial.code)),
            crate::VfsError::Io { source, .. } => match source.kind() {
                Io::NotFound => Self::NotFound,
                Io::PermissionDenied => Self::PermissionDenied,
                kind => {
                    let code = source.raw_os_error();
                    // An error with neither a number nor a kind of its own is
                    // told apart by what it says.
                    let text = (kind == Io::Other && code.is_none()).then(|| source.to_string());
                    Self::Io(kind, code, text)
                }
            },
            other => Self::Other(std::mem::discriminant(other)),
        }
    }
}

/// The remembered answer of an error question ("Apply to all errors").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ErrorPolicy {
    /// Skip every later failing item of the kind without asking.
    Skip,
    /// Retry every later failing item of the kind once; ask again when the
    /// retry fails.
    Retry,
}

/// What a job does about a failed item, from [`JobCtx::resolve_error`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorAction {
    Retry,
    Skip,
    Abort,
}

/// What a delete job does about a folder that holds read-only folders of the user,
/// from [`JobCtx::resolve_read_only`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadOnlyAction {
    /// Make them writable and delete them.
    Delete,
    /// Leave the folder as it is.
    Skip,
    Abort,
}

/// What a copy or move does about a symbolic link the destination cannot hold,
/// from [`JobCtx::resolve_links`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkAction {
    /// Copy the file or folder the link points to.
    CopyTargets,
    /// Leave the link out (it is reported as skipped).
    Skip,
    Abort,
}

/// The retries already spent on one failing item: an automatic retry
/// ("Apply to all errors" with Retry) happens once per item, then the user is
/// asked again. Create one per item, outside its retry loop.
#[derive(Clone, Copy, Debug, Default)]
pub struct ItemErrors {
    retried: bool,
    /// Nothing is left to try again: only Skip and Cancel are offered, and a
    /// remembered Retry does not count.
    no_retry: bool,
}

impl ItemErrors {
    /// For a failure after which the item cannot be tried again.
    #[must_use]
    pub fn no_retry() -> Self {
        Self {
            retried: false,
            no_retry: true,
        }
    }
}

impl JobCtx {
    /// A context for work of the program's own that runs outside the job
    /// queue (unpacking a skin): nobody sees its progress, and a question
    /// gets no answer.
    pub(crate) fn detached(cancel: CancelToken) -> Self {
        let (event_tx, _event_rx) = EventBus::new();
        Self {
            id: 0,
            cancel,
            pause: PauseControl::default(),
            registry: Arc::new(VfsRegistry::default()),
            platform: Arc::new(crate::BasicPlatform),
            conflict_policy: ConflictPolicy::Skip,
            event_tx: Arc::new(event_tx),
            progress: Mutex::new(JobProgress::default()),
            started: Instant::now(),
            started_bytes: 0,
            batch: JobBatch::default(),
            names: Mutex::default(),
            tried: Mutex::default(),
            left_locked: Mutex::default(),
            declined: Mutex::new(Vec::new()),
            efs_declined: std::sync::atomic::AtomicBool::new(false),
            blocker_budget: Mutex::new(BlockerBudget::default()),
            counting: Mutex::default(),
            aborted: std::sync::atomic::AtomicBool::new(false),
            report_despite_cancel: std::sync::atomic::AtomicBool::new(false),
            leftovers: Mutex::default(),
            set_aside: Mutex::default(),
            to_sync: Mutex::default(),
            replaced: Mutex::default(),
            shown_paths: Mutex::default(),
            staged: None,
            owners: OnceLock::new(),
            target_folders: crate::fileops::ops::TargetFolders::default(),
        }
    }

    /// Notes that what was at `location` has been replaced: an older step of the
    /// undo journal that left it there cannot be reversed any more.
    pub(crate) fn replaced(&self, location: &Location) {
        poison_safe_lock(&self.replaced).push(location.clone());
    }

    /// What was noted as replaced so far, also by a job that was cancelled or
    /// failed; empties the list.
    #[must_use]
    pub fn take_replaced(&self) -> Vec<Location> {
        std::mem::take(&mut *poison_safe_lock(&self.replaced))
    }

    /// From now on the job names `staged` (and what is below it) as `real`,
    /// in its progress, questions and reports. Only what is shown changes.
    pub(crate) fn show_as(&self, staged: &Path, real: &Path) {
        let mut paths = poison_safe_lock(&self.shown_paths);
        paths.push((staged.to_path_buf(), real.to_path_buf()));
        paths.sort_by_key(|(staged, _)| std::cmp::Reverse(staged.as_os_str().len()));
    }

    fn shown_path(&self, path: &Path) -> Option<PathBuf> {
        poison_safe_lock(&self.shown_paths)
            .iter()
            .find_map(|(staged, real)| {
                let below = path.strip_prefix(staged).ok()?;
                Some(if below.as_os_str().is_empty() {
                    real.clone()
                } else {
                    real.join(below)
                })
            })
    }

    /// [`Self::show_as`] for a message that names paths.
    fn shown_text(&self, mut text: String) -> String {
        for (staged, real) in poison_safe_lock(&self.shown_paths).iter() {
            text = text.replace(&staged.display().to_string(), &real.display().to_string());
        }
        text
    }

    fn shown_failure(&self, failure: FailureText) -> FailureText {
        failure.retold(|text| self.shown_text(text))
    }

    fn shown_outcome(&self, outcome: Outcome) -> Outcome {
        if poison_safe_lock(&self.shown_paths).is_empty() {
            return outcome;
        }
        match outcome {
            Outcome::Failed(message) => Outcome::Failed(self.shown_failure(message)),
            Outcome::Partial {
                errors,
                skipped,
                links,
            } => Outcome::Partial {
                errors: errors
                    .into_iter()
                    .map(|error| JobError {
                        location: self.shown(error.location),
                        message: self.shown_failure(error.message),
                    })
                    .collect(),
                skipped: skipped
                    .into_iter()
                    .map(|location| self.shown(location))
                    .collect(),
                links,
            },
            other => other,
        }
    }

    /// `location` as the user knows it: a staged file as the member it is.
    fn shown(&self, location: Location) -> Location {
        if let Location::Local(path) = &location
            && let Some(real) = self.shown_path(path)
        {
            return Location::Local(real);
        }
        self.staged
            .as_ref()
            .and_then(|staged| staged.member(&location))
            .unwrap_or(location)
    }

    /// Whether `location` is a member unpacked into the staging folder.
    pub(crate) fn is_staged(&self, location: &Location) -> bool {
        self.staged
            .as_ref()
            .is_some_and(|staged| staged.inner(location).is_some())
    }

    /// The owner of the original `location`, where `known` is what is known of
    /// the item there: a staged file belongs to whom the archive says.
    pub(crate) fn original_owner(
        &self,
        location: &Location,
        known: Option<Owner>,
    ) -> Option<Owner> {
        if let Some(staged) = &self.staged
            && let Some(inner) = staged.inner(location)
        {
            return staged.owners.get(inner).copied();
        }
        known
    }

    /// The decision about the owner of what the job makes at `dst`, when it has
    /// to do something about it.
    pub(crate) fn owners_at(&self, dst: &Location) -> Option<&Owners> {
        self.owners
            .get()?
            .as_ref()
            .filter(|owners| owners.covers(dst))
    }

    /// Whether the time of the file at `location` is not its own.
    pub(crate) fn is_undated(&self, location: &Location) -> bool {
        self.staged.as_ref().is_some_and(
            |staged| matches!(location, Location::Local(path) if staged.undated.contains(path)),
        )
    }

    /// Notes `temp`, a temporary file this job made and could not remove
    /// (the connection dropped): tried again before the next file is written
    /// and when the job ends.
    pub(crate) fn left_behind(&self, temp: &Location) {
        crate::unfinished::left(temp);
        let mut leftovers = poison_safe_lock(&self.leftovers);
        if !leftovers.contains(temp) {
            leftovers.push(temp.clone());
        }
    }

    /// Notes that the file that was at `name` is now at `aside` and may stay
    /// there: the job says so when it ends.
    pub(crate) fn set_aside(&self, name: &Location, aside: &Location) {
        crate::unfinished::left(aside);
        poison_safe_lock(&self.set_aside).push((name.clone(), aside.clone()));
    }

    pub(crate) fn sync_at_end(&self, folder: &Path) {
        let mut folders = poison_safe_lock(&self.to_sync);
        if !folders.iter().any(|known| known == folder) {
            folders.push(folder.to_path_buf());
        }
    }

    pub(crate) fn take_sync_at_end(&self) -> Vec<PathBuf> {
        std::mem::take(&mut poison_safe_lock(&self.to_sync))
    }

    fn set_aside_errors(&self) -> Vec<JobError> {
        std::mem::take(&mut *poison_safe_lock(&self.set_aside))
            .into_iter()
            .map(|(name, aside)| JobError {
                // Translators: an old file that should have been replaced; {name} is its name now, a path or address.
                message: crate::i18n::gettext(
                    "The previous file could not be put back under this name. It may be here as {name}",
                )
                .fill(&[("name", &aside)]).into(),
                location: name,
            })
            .collect()
    }

    pub(crate) fn is_left_behind(&self, temp: &Location) -> bool {
        poison_safe_lock(&self.leftovers).contains(temp)
    }

    /// Removes what [`Self::left_behind`] noted on the server of `answered`,
    /// which has just answered. Stops at the first that still cannot be
    /// removed, which goes to the end of the line.
    pub(crate) fn remove_left_behind(&self, answered: &Location) {
        let server = server_of(answered);
        let mut leftovers = poison_safe_lock(&self.leftovers);
        while let Some(at) = leftovers.iter().position(|temp| server_of(temp) == server) {
            let temp = leftovers.remove(at);
            let vfs = holder(&self.registry, &temp);
            match vfs.remove(&temp, false) {
                Ok(()) => crate::unfinished::gone(&temp),
                Err(error) if is_gone(vfs.as_ref(), &temp, &error) => {
                    crate::unfinished::gone(&temp);
                }
                Err(_) => {
                    leftovers.push(temp);
                    return;
                }
            }
        }
    }

    /// The last try at the end of the job: what still cannot be removed. A
    /// cancelled job waits a few seconds at most for a silent server.
    fn leftover_errors(&self) -> Vec<JobError> {
        let leftovers = std::mem::take(&mut *poison_safe_lock(&self.leftovers));
        if leftovers.is_empty() {
            return Vec::new();
        }
        let (send, answers) = std::sync::mpsc::channel();
        let registry = Arc::clone(&self.registry);
        let temps = leftovers.clone();
        // On a thread of its own, which is left to itself if it hangs: it
        // removes only what this job made.
        let started = std::thread::Builder::new()
            .name("lcmd-leftovers".to_owned())
            .spawn(move || sweep(&registry, &temps, &send));
        let mut reasons: Vec<Option<Option<FailureText>>> = vec![None; leftovers.len()];
        let mut deadline = None;
        while started.is_ok() {
            match answers.recv_timeout(Duration::from_millis(50)) {
                Ok((index, reason)) => reasons[index] = Some(reason),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
            if self.cancel.is_cancelled()
                && *deadline.get_or_insert_with(|| Instant::now() + LEFTOVER_PATIENCE)
                    <= Instant::now()
            {
                break;
            }
        }
        let left = leftovers
            .into_iter()
            .zip(reasons)
            .filter_map(|(temp, reason)| match reason {
                Some(None) => None,
                Some(Some(reason)) => Some((temp, reason)),
                None => Some((
                    temp,
                    crate::i18n::gettext("the server did not answer in time").into(),
                )),
            })
            .collect();
        leftover_report(left)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub fn wait_if_paused(&self) {
        self.pause.wait();
    }

    /// Names the item being worked on without publishing: the next count does.
    pub(crate) fn name_current(&self, location: &Location) {
        poison_safe_lock(&self.progress).current = Some(self.shown(location.clone()));
    }

    pub fn set_progress(&self, mut progress: JobProgress) {
        progress.renamed = self.names().changed();
        progress.current = progress.current.map(|current| self.shown(current));
        progress.phase_target = progress.phase_target.map(|target| self.shown(target));
        progress.note = progress.note.map(|note| self.shown_text(note));
        if progress.phase != JobPhase::Transferring {
            // Nothing is being transferred: never claim a speed or an ETA.
            progress.speed_bps = 0;
            progress.eta = None;
            *poison_safe_lock(&self.progress) = progress.clone();
            self.event_tx.send(&JobEvent::Progress {
                id: self.id,
                progress,
            });
            return;
        }
        let elapsed_ms = self.started.elapsed().as_millis().max(1);
        let transferred = u128::from(progress.bytes_done.saturating_sub(self.started_bytes));
        let speed = transferred.saturating_mul(1000).checked_div(elapsed_ms);
        progress.speed_bps = speed
            .and_then(|value| u64::try_from(value).ok())
            .unwrap_or(u64::MAX);
        // Without a total (undo counts its steps only) there is nothing to
        // estimate.
        if progress.speed_bps > 0 && progress.bytes_total > 0 {
            let remaining = progress.bytes_total.saturating_sub(progress.bytes_done);
            let remaining = u128::from(remaining);
            let speed = u128::from(progress.speed_bps);
            let seconds = remaining.div_ceil(speed);
            if let Ok(seconds) = u64::try_from(seconds) {
                progress.eta = Some(Duration::from_secs(seconds));
            }
        }
        *poison_safe_lock(&self.progress) = progress.clone();
        self.event_tx.send(&JobEvent::Progress {
            id: self.id,
            progress,
        });
    }

    /// Says that `done` items of the plan are finished (copied, skipped or
    /// failed). The count never goes back and never passes the total.
    pub(crate) fn items_done(&self, done: u64) {
        let (outer, published) = {
            let counting = poison_safe_lock(&self.counting);
            (counting.outer, counting.published)
        };
        let changed = {
            let mut progress = poison_safe_lock(&self.progress);
            let limit = outer.map_or(progress.files_total, |outer| {
                outer.min(progress.files_total)
            });
            let done = done.min(limit);
            let changed = done > progress.files_done;
            if changed {
                progress.files_done = done;
            }
            changed
        };
        if changed && published.is_none_or(|at| at.elapsed() >= COUNT_EVERY) {
            self.publish_progress();
        }
    }

    /// One more item of the plan is finished.
    pub(crate) fn item_done(&self) {
        let done = poison_safe_lock(&self.progress).files_done;
        self.items_done(done.saturating_add(1));
    }

    /// Notes how many items a move moved.
    pub(crate) fn set_moved(&self, moved: u64) {
        if moved > 0 {
            poison_safe_lock(&self.progress).moved = moved;
            self.publish_progress();
        }
    }

    /// Publishes the progress as it is, with the count of finished items.
    pub(crate) fn publish_progress(&self) {
        poison_safe_lock(&self.counting).published = Some(Instant::now());
        self.set_progress(self.progress());
    }

    /// Takes the count and the bytes back to `done` and `bytes`, before an
    /// item is tried again from its start.
    pub(crate) fn rewind(&self, done: u64, bytes: u64) {
        let mut progress = poison_safe_lock(&self.progress);
        progress.files_done = done;
        progress.bytes_done = bytes;
    }

    /// Counts the entries finished inside a folder being copied, up to `limit`
    /// (the count the folder ends at); `None` stops counting them.
    pub(crate) fn count_entries_up_to(&self, limit: Option<u64>) {
        poison_safe_lock(&self.counting).entries = limit;
    }

    /// One entry of a folder being copied is finished.
    pub(crate) fn entry_done(&self) {
        let limit = poison_safe_lock(&self.counting).entries;
        if let Some(limit) = limit {
            let done = poison_safe_lock(&self.progress).files_done;
            self.items_done(done.saturating_add(1).min(limit));
        }
    }

    /// Keeps the count of one operation of a batch at `limit` or below, however
    /// that operation counts; `None` lifts the bound.
    pub(crate) fn limit_items(&self, limit: Option<u64>) {
        poison_safe_lock(&self.counting).outer = limit;
    }

    /// Enters a non-transferring phase; the returned guard switches back to
    /// `Transferring` when dropped (also on error paths).
    pub fn enter_phase(&self, phase: JobPhase, target: &Location) -> PhaseGuard<'_> {
        let mut progress = self.progress();
        progress.phase = phase;
        progress.phase_target = Some(target.clone());
        self.set_progress(progress);
        PhaseGuard { ctx: self }
    }

    pub fn progress(&self) -> JobProgress {
        poison_safe_lock(&self.progress).clone()
    }

    pub fn ask_conflict(
        &self,
        src: Location,
        dst: Location,
        src_meta: Option<String>,
        dst_meta: Option<String>,
    ) -> Answer {
        self.ask_conflict_offering(src, dst, src_meta, dst_meta, ConflictOffers::default())
            .plain()
    }

    /// As [`Self::ask_conflict`], for a job that also carries out the answers
    /// in `offers`. Once files of the same size and time are to be skipped
    /// ([`Self::skip_same_files`]), those get [`Answer::Skip`] without a
    /// question, a folder onto a folder gets [`Answer::SkipSame`], and only
    /// the files that differ are asked about.
    pub fn ask_conflict_offering(
        &self,
        src: Location,
        dst: Location,
        src_meta: Option<String>,
        dst_meta: Option<String>,
        mut offers: ConflictOffers,
    ) -> Answer {
        if let Some(answer) = self.conflict_policy.answer() {
            return answer;
        }
        // A time made up for a file that has none says nothing.
        if self.is_undated(&src) {
            offers.same = offers.same.map(|_| false);
        }
        let skipping =
            self.conflict_policy == ConflictPolicy::SkipSame || self.batch.remembered().skip_same;
        if skipping && let Some(same) = offers.same {
            return self.skip_or_ask(same, src, dst, src_meta, dst_meta, offers);
        }
        let answer = self.put_conflict(
            src.clone(),
            dst.clone(),
            src_meta.clone(),
            dst_meta.clone(),
            offers,
        );
        let (all, chosen) = match &answer {
            Answer::ApplyToAll(inner) => (true, &**inner),
            answer => (false, answer),
        };
        if *chosen != Answer::SkipSame {
            return answer;
        }
        // A job that does not offer it: nothing is replaced.
        let Some(same) = offers.same else {
            return Answer::Skip;
        };
        if all {
            self.skip_same_files();
        }
        self.skip_or_ask(same, src, dst, src_meta, dst_meta, offers)
    }

    /// As [`Self::ask_conflict`], for a job that can tell whether the two are
    /// files of the same size and time (`same`) and so also carries out
    /// [`Answer::SkipSame`].
    pub(crate) fn ask_conflict_comparing(
        &self,
        src: Location,
        dst: Location,
        src_meta: Option<String>,
        dst_meta: Option<String>,
        same: bool,
    ) -> Answer {
        let offers = ConflictOffers {
            same: Some(same),
            ..ConflictOffers::default()
        };
        self.ask_conflict_offering(src, dst, src_meta, dst_meta, offers)
            .plain()
    }

    /// From now on files of the same size and modification time are skipped
    /// without a question, for this job and the others of its batch.
    pub(crate) fn skip_same_files(&self) {
        self.batch.remembered().skip_same = true;
    }

    /// The conflict `offers` describes under "skip if same size and date".
    fn skip_or_ask(
        &self,
        same: bool,
        src: Location,
        dst: Location,
        src_meta: Option<String>,
        dst_meta: Option<String>,
        offers: ConflictOffers,
    ) -> Answer {
        if offers.folders {
            Answer::SkipSame
        } else if same {
            Answer::Skip
        } else {
            self.ask_differing(src, dst, src_meta, dst_meta, offers)
        }
    }

    /// Asks about two files that differ, under "skip if same size and date": that choice is not offered again, and an answer "to all"
    /// holds for the others that differ only.
    pub(crate) fn ask_differing(
        &self,
        src: Location,
        dst: Location,
        src_meta: Option<String>,
        dst_meta: Option<String>,
        mut offers: ConflictOffers,
    ) -> Answer {
        let remembered = self.batch.remembered().differing.clone();
        if let Some(answer) = remembered
            && (offers.resume || answer != Answer::Resume)
        {
            return answer;
        }
        offers.same = None;
        match self.put_conflict(src, dst, src_meta, dst_meta, offers) {
            Answer::ApplyToAll(answer) => {
                // A typed name is for one item only.
                let all = match *answer {
                    Answer::Rename(_) => Answer::Rename(String::new()),
                    Answer::RenameExisting(_) => Answer::RenameExisting(String::new()),
                    ref other => other.clone(),
                };
                if all != Answer::SkipSame {
                    let mut remembered = self.batch.remembered();
                    remembered.skip_same = true;
                    remembered.differing = Some(all);
                }
                *answer
            }
            answer => answer,
        }
    }

    /// Puts the "already exists" question to the user and waits.
    fn put_conflict(
        &self,
        src: Location,
        dst: Location,
        src_meta: Option<String>,
        dst_meta: Option<String>,
        offers: ConflictOffers,
    ) -> Answer {
        let (tx, rx) = mpsc::channel();
        self.event_tx.send(&JobEvent::Question {
            id: self.id,
            question: JobQuestion::Conflict {
                src: self.shown(src),
                dst,
                src_meta,
                dst_meta,
                offers,
            },
            reply: tx,
        });
        self.wait_for_answer(&rx)
    }

    /// What to do with `src`, which cannot replace `dst` for `why`: the
    /// answer remembered for that reason ("Apply to all"), else the user's to
    /// [`JobQuestion::NameTaken`]. A job that asks no conflict questions
    /// skips what its policy cannot carry out.
    pub(crate) fn ask_blocked(
        &self,
        why: Blocked,
        src: Location,
        dst: Location,
        src_meta: Option<String>,
        dst_meta: Option<String>,
    ) -> Answer {
        if let Some((_, answer)) = self
            .batch
            .remembered()
            .blocked
            .iter()
            .find(|(known, _)| *known == why)
        {
            return answer.clone();
        }
        if let Some(answer) = self.conflict_policy.answer() {
            return match answer {
                Answer::Rename(_) => answer,
                _ => Answer::Skip,
            };
        }
        let question = JobQuestion::NameTaken {
            src: self.shown(src),
            dst,
            src_meta,
            dst_meta,
            why,
        };
        match self.ask(question) {
            Answer::ApplyToAll(answer) => {
                // A typed name is for one item only.
                let all = match *answer {
                    Answer::Rename(_) => Answer::Rename(String::new()),
                    Answer::RenameExisting(_) => Answer::RenameExisting(String::new()),
                    ref other => other.clone(),
                };
                self.batch.remembered().blocked.push((why, all));
                *answer
            }
            answer => answer,
        }
    }

    /// Puts `question` to the user and waits.
    pub(crate) fn ask(&self, question: JobQuestion) -> Answer {
        let (tx, rx) = mpsc::channel();
        self.event_tx.send(&JobEvent::Question {
            id: self.id,
            question,
            reply: tx,
        });
        self.wait_for_answer(&rx)
    }

    pub(crate) fn names(&self) -> MutexGuard<'_, Names> {
        poison_safe_lock(&self.names)
    }

    pub(crate) fn name_policy(&self) -> Option<NamePolicy> {
        self.batch.remembered().names
    }

    pub(crate) fn set_name_policy(&self, policy: NamePolicy) {
        self.batch.remembered().names = Some(policy);
    }

    /// The answer the unpacks of this batch give to every conflict.
    pub(crate) fn batch_conflict(&self) -> Option<Answer> {
        self.batch.remembered().conflict.clone()
    }

    pub(crate) fn remember_batch_conflict(&self, answer: &Answer) {
        self.batch.remembered().conflict = Some(answer.clone());
    }

    /// The answer about the owner of the copies that holds for this batch.
    pub(crate) fn batch_owner(&self) -> Option<CopyOwner> {
        self.batch.remembered().owner
    }

    /// Asks whom the copies belong to ([`JobQuestion::CopyOwner`]), for the
    /// whole batch; `None` when the user cancels.
    pub(crate) fn ask_copy_owner(&self, question: JobQuestion) -> Option<CopyOwner> {
        let owner = match self.ask(question) {
            Answer::TargetOwner => CopyOwner::TargetFolder,
            Answer::OriginalOwner => CopyOwner::Original,
            _ => return None,
        };
        self.batch.remembered().owner = Some(owner);
        Some(owner)
    }

    /// The archive the job left out because the user skips locked ones.
    fn left_locked(&self) -> Option<Location> {
        poison_safe_lock(&self.left_locked).clone()
    }

    /// Asks what to do with `dst` after a resume found that it is not a
    /// partial copy of `src`: [`Answer::Overwrite`], `Skip` or `Abort`.
    pub fn ask_not_partial_copy(&self, src: Location, dst: Location) -> Answer {
        let answer_of = |overwrite| {
            if overwrite {
                Answer::Overwrite
            } else {
                Answer::Skip
            }
        };
        if let Some(overwrite) = self.batch.remembered().not_partial {
            return answer_of(overwrite);
        }
        let src = self.shown(src);
        match self.ask(JobQuestion::NotPartialCopy { src, dst }) {
            Answer::ApplyToAll(answer) => {
                if matches!(*answer, Answer::Overwrite | Answer::Skip) {
                    self.batch.remembered().not_partial = Some(*answer == Answer::Overwrite);
                }
                *answer
            }
            answer => answer,
        }
    }

    /// Asks whether to go on although `destination` has `available` bytes free
    /// and the job needs about `needed` ([`JobQuestion::NotEnoughSpace`]).
    /// `true` to go on anyway; `false` when the user cancels (the job is then
    /// cancelled too).
    pub fn ask_not_enough_space(
        &self,
        destination: Location,
        needed: u64,
        available: u64,
        moving: bool,
    ) -> bool {
        let (tx, rx) = mpsc::channel();
        self.event_tx.send(&JobEvent::Question {
            id: self.id,
            question: JobQuestion::NotEnoughSpace {
                destination,
                needed,
                available,
                moving,
            },
            reply: tx,
        });
        self.wait_for_answer(&rx) == Answer::Retry
    }

    /// Asks what to do about files that `destination` cannot store because of
    /// their size ([`JobQuestion::FilesTooLarge`]). `true` to skip them and
    /// carry out the rest; `false` when the user cancels.
    pub fn ask_files_too_large(
        &self,
        destination: Location,
        files: Vec<Location>,
        count: usize,
        reason: String,
        moving: bool,
    ) -> bool {
        let (tx, rx) = mpsc::channel();
        self.event_tx.send(&JobEvent::Question {
            id: self.id,
            question: JobQuestion::FilesTooLarge {
                destination,
                files,
                count,
                reason,
                moving,
            },
            reply: tx,
        });
        self.wait_for_answer(&rx) == Answer::Skip
    }

    /// What to do about `items`, which the Recycle Bin does not take for `reason`
    /// ([`JobQuestion::NotRecyclable`]): one answer for all of them.
    pub fn ask_not_recyclable(&self, items: &[Location], reason: CannotRecycle) -> Answer {
        let (tx, rx) = mpsc::channel();
        self.event_tx.send(&JobEvent::Question {
            id: self.id,
            question: JobQuestion::NotRecyclable {
                files: items
                    .iter()
                    .take(crate::ops::NAMED_FILES)
                    .cloned()
                    .collect(),
                count: items.len(),
                reason,
            },
            reply: tx,
        });
        self.wait_for_answer(&rx)
    }

    /// The one place where jobs decide what to do about a failed item: applies the
    /// job's remembered "Apply to all errors" choice, else asks the user. Every
    /// job that reports errors goes through here (never ask the question
    /// directly), so they all behave the same way. The caller records a skipped
    /// item as a job error and loops on [`ErrorAction::Retry`] with the same
    /// `item`.
    pub fn resolve_error(
        &self,
        loc: Location,
        err: &VfsErrorCompat,
        item: &mut ItemErrors,
    ) -> ErrorAction {
        let policy = self
            .batch
            .remembered()
            .error
            .iter()
            .find(|(kind, _)| *kind == err.kind)
            .map(|(_, policy)| *policy);
        match policy {
            Some(ErrorPolicy::Skip) => return ErrorAction::Skip,
            Some(ErrorPolicy::Retry) if !item.retried && !item.no_retry => {
                item.retried = true;
                return ErrorAction::Retry;
            }
            _ => {}
        }
        let answer = self.ask_error(loc, err, !item.no_retry);
        let (answer, all) = match answer {
            Answer::ApplyToAll(inner) => (*inner, true),
            other => (other, false),
        };
        match answer {
            Answer::Retry if !item.no_retry => {
                item.retried = true;
                if all {
                    self.remember_error(&err.kind, ErrorPolicy::Retry);
                }
                ErrorAction::Retry
            }
            Answer::Skip => {
                if all {
                    self.remember_error(&err.kind, ErrorPolicy::Skip);
                }
                ErrorAction::Skip
            }
            _ => {
                self.aborted
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                ErrorAction::Abort
            }
        }
    }

    fn remember_error(&self, kind: &ErrorKind, policy: ErrorPolicy) {
        let mut remembered = self.batch.remembered();
        remembered.error.retain(|(known, _)| known != kind);
        remembered.error.push((kind.clone(), policy));
    }

    /// Whether the user chose to abort at an error question, for a job made of
    /// several operations: the one asked may end as partly done only.
    pub(crate) fn aborted(&self) -> bool {
        self.aborted.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Keeps the job's outcome when it is cancelled: something the user has
    /// to know about (where an item is that could not be put back) would be
    /// lost in "cancelled".
    pub(crate) fn report_despite_cancel(&self) {
        self.report_despite_cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn reports_despite_cancel(&self) -> bool {
        self.report_despite_cancel
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// What to do about the symbolic link `link`, which the destination cannot
    /// hold: the job's remembered choice ("Apply to all", so the question comes
    /// once per job), else the user's answer to [`JobQuestion::LinksNotStored`].
    pub fn resolve_links(&self, link: Location) -> LinkAction {
        if let Some(action) = self.batch.remembered().links {
            return action;
        }
        let (tx, rx) = mpsc::channel();
        self.event_tx.send(&JobEvent::Question {
            id: self.id,
            question: JobQuestion::LinksNotStored { link },
            reply: tx,
        });
        let (answer, all) = match self.wait_for_answer(&rx) {
            Answer::ApplyToAll(inner) => (*inner, true),
            other => (other, false),
        };
        let action = match answer {
            Answer::CopyTargets => LinkAction::CopyTargets,
            Answer::Skip => LinkAction::Skip,
            _ => return LinkAction::Abort,
        };
        if all {
            self.batch.remembered().links = Some(action);
        }
        action
    }

    /// What to do about the folder `loc` to delete, which holds read-only folders
    /// of the user ([`crate::VfsError::ReadOnlyFolders`]): the job's remembered
    /// choice ("Apply to all", so the question comes once per job), else the user's
    /// answer to [`JobQuestion::ReadOnlyFolders`].
    pub fn resolve_read_only(&self, loc: Location) -> ReadOnlyAction {
        if let Some(action) = self.batch.remembered().read_only {
            return action;
        }
        let (tx, rx) = mpsc::channel();
        self.event_tx.send(&JobEvent::Question {
            id: self.id,
            question: JobQuestion::ReadOnlyFolders { loc },
            reply: tx,
        });
        let (answer, all) = match self.wait_for_answer(&rx) {
            Answer::ApplyToAll(inner) => (*inner, true),
            other => (other, false),
        };
        let action = match answer {
            Answer::Delete => ReadOnlyAction::Delete,
            Answer::Skip => ReadOnlyAction::Skip,
            _ => return ReadOnlyAction::Abort,
        };
        if all {
            self.batch.remembered().read_only = Some(action);
        }
        action
    }

    /// The message of `err` with the sentence naming the programs that hold
    /// the item, looked up on the first call (later calls reuse it) while the
    /// job's [`BlockerBudget`] lasts; after that, the plain message. This is
    /// the text of the question and of the job's error list. Its plain
    /// sentence is only for an item that nobody is found to hold: the names of
    /// the programs are what to read then.
    pub fn error_text(&self, err: &VfsErrorCompat) -> FailureText {
        err.full
            .get_or_init(|| {
                if !err.lookup_possible() {
                    return err.alone();
                }
                {
                    let mut budget = poison_safe_lock(&self.blocker_budget);
                    if budget.items == 0 || budget.time.is_zero() {
                        return err.alone();
                    }
                    budget.items -= 1;
                }
                let started = Instant::now();
                let text = err.text_with(crate::platform::blockers::users);
                let mut budget = poison_safe_lock(&self.blocker_budget);
                budget.time = budget.time.saturating_sub(started.elapsed());
                if text == err.text {
                    err.alone()
                } else {
                    text.into()
                }
            })
            .clone()
    }

    fn ask_error(&self, loc: Location, err: &VfsErrorCompat, can_retry: bool) -> Answer {
        // Looked up here, on the job's thread, again for every retry.
        let text = self.error_text(err);
        let summary = text.technical().map(|_| text.plain().to_owned());
        let (tx, rx) = mpsc::channel();
        self.event_tx.send(&JobEvent::Question {
            id: self.id,
            question: JobQuestion::Error {
                loc: self.shown(loc),
                err: self.shown_text(text.to_string()),
                summary,
                can_retry,
            },
            reply: tx,
        });
        self.wait_for_answer(&rx)
    }

    /// Asks for the password of the encrypted archive `archive` (`wrong`: the last
    /// one was refused). `None` when the user cancels (or the job is cancelled).
    pub fn ask_password(&self, archive: Location, wrong: bool) -> Option<crate::Password> {
        let can_skip = self.batch.0.several;
        match self.ask(JobQuestion::Password {
            archive: archive.clone(),
            wrong,
            can_skip,
        }) {
            Answer::Password(password) => {
                self.batch.typed(&password);
                Some(password)
            }
            Answer::Skip if can_skip => {
                *poison_safe_lock(&self.left_locked) = Some(archive);
                None
            }
            Answer::ApplyToAll(answer) if can_skip && *answer == Answer::Skip => {
                self.batch.skip_locked();
                *poison_safe_lock(&self.left_locked) = Some(archive);
                None
            }
            _ => None,
        }
    }

    /// The password typed earlier in this batch that opens `archive`, if any.
    /// It is handed out once: when the job refuses it after all, the user is
    /// asked.
    fn earlier_password(&self, archive: &Location) -> Option<crate::Password> {
        if poison_safe_lock(&self.tried).contains(archive) {
            return None;
        }
        let passwords = poison_safe_lock(&self.batch.0.passwords).clone();
        let archives = self.registry.archives();
        let found = passwords.into_iter().rev().find(|password| {
            archives
                .check_password(archive, password, &self.cancel)
                .is_ok()
        })?;
        poison_safe_lock(&self.tried).push(archive.clone());
        Some(found)
    }

    /// The password of the encrypted volume or disk image `volume` that the job
    /// may skip: the remembered one unless `wrong`, else asked for with a
    /// "Skip this volume" choice (and remembered for the running program).
    /// `Ok(None)` when the user skips it (this and every later call for
    /// `volume` of this job); cancelling the question cancels the job.
    pub fn volume_password(
        &self,
        volume: &Location,
        wrong: bool,
    ) -> Result<Option<crate::Password>, crate::VfsError> {
        self.locked_password(volume, wrong, Locked::Volume)
    }

    /// [`JobCtx::volume_password`] for the encrypted folder `folder` of a file
    /// system (fscrypt): the question names a folder ("Skip this folder").
    pub fn folder_password(
        &self,
        folder: &Location,
        wrong: bool,
    ) -> Result<Option<crate::Password>, crate::VfsError> {
        self.locked_password(folder, wrong, Locked::Folder)
    }

    fn locked_password(
        &self,
        volume: &Location,
        wrong: bool,
        kind: Locked,
    ) -> Result<Option<crate::Password>, crate::VfsError> {
        if self.volume_declined(volume) {
            return Ok(None);
        }
        let archives = self.registry.archives();
        // A password tried unasked that turns out wrong was not typed for this one.
        let mut wrong = wrong;
        if wrong {
            archives.forget_password(volume);
            wrong = !poison_safe_lock(&self.tried).contains(volume);
        } else if let Some(password) = archives.password_for(volume) {
            return Ok(Some(password));
        }
        if self.is_cancelled() {
            return Err(crate::VfsError::Cancelled);
        }
        if let Some(password) = self.earlier_password(volume) {
            archives.remember_password(volume, password.clone());
            return Ok(Some(password));
        }
        if self.batch.skips_locked() {
            poison_safe_lock(&self.declined).push(volume.clone());
            return Ok(None);
        }
        let (tx, rx) = mpsc::channel();
        self.event_tx.send(&JobEvent::Question {
            id: self.id,
            question: JobQuestion::VolumePassword {
                archive: volume.clone(),
                wrong,
                kind,
            },
            reply: tx,
        });
        match self.wait_for_answer(&rx) {
            Answer::Password(password) => {
                poison_safe_lock(&self.tried).retain(|known| known != volume);
                archives.remember_password(volume, password.clone());
                self.batch.typed(&password);
                Ok(Some(password))
            }
            Answer::Skip => {
                poison_safe_lock(&self.declined).push(volume.clone());
                Ok(None)
            }
            Answer::ApplyToAll(answer) if *answer == Answer::Skip => {
                self.batch.skip_locked();
                poison_safe_lock(&self.declined).push(volume.clone());
                Ok(None)
            }
            _ => {
                self.cancel.cancel();
                Err(crate::VfsError::Cancelled)
            }
        }
    }

    /// Asks for a certificate for the file `file` encrypted with EFS, which
    /// `needed` says who it is encrypted for (`again`: the one given last did
    /// not fit). `Ok(true)` when the user gave one (loaded into the session's
    /// certificates: retry), `Ok(false)` when the user skips such files (this
    /// and every later one of the job, without asking again); cancelling the
    /// question cancels the job.
    pub fn efs_certificate(
        &self,
        file: &Location,
        needed: &crate::CertificateNeeded,
        again: bool,
    ) -> Result<bool, crate::VfsError> {
        use std::sync::atomic::Ordering as Atomic;
        if self.efs_declined.load(Atomic::Relaxed) {
            return Ok(false);
        }
        if self.is_cancelled() {
            return Err(crate::VfsError::Cancelled);
        }
        let (tx, rx) = mpsc::channel();
        self.event_tx.send(&JobEvent::Question {
            id: self.id,
            question: JobQuestion::Certificate {
                file: file.clone(),
                users: needed.users.clone(),
                again,
            },
            reply: tx,
        });
        match self.wait_for_answer(&rx) {
            Answer::Retry => Ok(true),
            Answer::Skip => {
                self.efs_declined.store(true, Atomic::Relaxed);
                Ok(false)
            }
            _ => {
                self.cancel.cancel();
                Err(crate::VfsError::Cancelled)
            }
        }
    }

    /// Runs `attempt` on the file `file`, asking for a certificate while it
    /// fails for want of one ([`JobCtx::efs_certificate`]). `Ok(None)` when
    /// the user skips such files: the error to report then is returned as
    /// `Err` of the inner result.
    pub fn with_efs_certificate<T, E>(
        &self,
        file: &Location,
        mut attempt: impl FnMut() -> Result<T, E>,
        needed: impl Fn(&E) -> Option<crate::CertificateNeeded>,
    ) -> Result<Result<T, E>, crate::VfsError> {
        let mut again = false;
        loop {
            match attempt() {
                Err(error) => {
                    let Some(problem) = needed(&error) else {
                        return Ok(Err(error));
                    };
                    if !self.efs_certificate(file, &problem, again)? {
                        return Ok(Err(error));
                    }
                    again = true;
                }
                result => return Ok(result),
            }
        }
    }

    /// Whether the user chose to skip the files encrypted with EFS in this
    /// job.
    pub fn efs_declined(&self) -> bool {
        self.efs_declined.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether the user skipped the encrypted volume or image `volume` in this job.
    pub fn volume_declined(&self, volume: &Location) -> bool {
        poison_safe_lock(&self.declined).contains(volume)
    }

    /// The password of `archive`: the remembered one unless `wrong`, else asked for
    /// (and remembered for the running program). Cancelling the question cancels the
    /// job: `Err(Cancelled)`.
    pub fn archive_password(
        &self,
        archive: &Location,
        wrong: bool,
    ) -> Result<crate::Password, crate::VfsError> {
        let archives = self.registry.archives();
        // As in `locked_password`: a password tried unasked was not typed for this one.
        let mut wrong = wrong;
        if wrong {
            archives.forget_password(archive);
            wrong = !poison_safe_lock(&self.tried).contains(archive);
        } else if let Some(password) = archives.password_for(archive) {
            return Ok(password);
        }
        if self.is_cancelled() {
            return Err(crate::VfsError::Cancelled);
        }
        if let Some(password) = self.earlier_password(archive) {
            archives.remember_password(archive, password.clone());
            return Ok(password);
        }
        if self.batch.skips_locked() {
            *poison_safe_lock(&self.left_locked) = Some(archive.clone());
            return Err(crate::VfsError::Cancelled);
        }
        let Some(password) = self.ask_password(archive.clone(), wrong) else {
            if self.left_locked().is_none() {
                self.cancel.cancel();
            }
            return Err(crate::VfsError::Cancelled);
        };
        // Typed for this one: a refusal of it is said.
        poison_safe_lock(&self.tried).retain(|known| known != archive);
        archives.remember_password(archive, password.clone());
        Ok(password)
    }

    /// Runs `attempt` again for as long as it fails for an archive password
    /// ([`crate::VfsError::password`]), asking for the password each time (with
    /// "wrong" after a refused one). The attempt must leave nothing behind when it
    /// fails (a wrong password is noticed only while reading). Cancelling the
    /// question cancels the job.
    pub fn with_archive_password<T>(
        &self,
        mut attempt: impl FnMut() -> Result<T, crate::VfsError>,
    ) -> Result<T, crate::VfsError> {
        loop {
            match attempt() {
                Err(error) => {
                    let Some(problem) = error.password().cloned() else {
                        return Err(error);
                    };
                    if problem.wrong {
                        self.archive_password(&problem.archive, true)?;
                    } else {
                        // Asked for even when one is remembered: the attempt did not
                        // use it, so it is not the one this archive needs.
                        self.registry.archives().forget_password(&problem.archive);
                        self.archive_password(&problem.archive, false)?;
                    }
                }
                result => return result,
            }
        }
    }

    fn wait_for_answer(&self, rx: &mpsc::Receiver<Answer>) -> Answer {
        loop {
            if self.is_cancelled() {
                return Answer::Abort;
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(answer) => return answer,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Answer::Abort,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

/// A failed item's error as [`JobCtx::resolve_error`] takes it: the message,
/// and the paths whose holders are looked up when the question is asked (only
/// for errors that mean "in use by another process", see
/// [`crate::platform::blockers::paths_to_check`]).
pub struct VfsErrorCompat {
    text: String,
    /// The plain sentence for the error, when lcmd knows it.
    summary: Option<String>,
    kind: ErrorKind,
    /// The system says "access denied", which on Windows is also its answer
    /// for something that is open: when somebody is found to use the item,
    /// that is the reason, not a missing permission. Also set for
    /// [`Self::in_use`].
    denied: bool,
    /// The item the question is about, when it is a local one.
    item: Option<std::path::PathBuf>,
    paths: Vec<std::path::PathBuf>,
    /// The file the item was to replace ([`Self::or_target`]).
    target: Option<std::path::PathBuf>,
    /// The message with the blockers, looked up on first use.
    full: std::cell::OnceCell<FailureText>,
}

impl VfsErrorCompat {
    /// The error of `location`'s item; its message gets a sentence naming the
    /// processes that use the item when the error says it is in use.
    pub fn of(error: &crate::VfsError, location: &Location) -> Self {
        Self {
            text: error.to_string(),
            summary: crate::plain_error::sentence(error),
            kind: ErrorKind::of(error),
            denied: match error {
                crate::VfsError::PermissionDenied(_) => true,
                crate::VfsError::Io { source, .. } => {
                    source.kind() == std::io::ErrorKind::PermissionDenied
                }
                _ => false,
            },
            item: match location {
                Location::Local(path) => Some(path.clone()),
                _ => None,
            },
            paths: crate::platform::blockers::paths_to_check(error, location),
            target: None,
            full: std::cell::OnceCell::new(),
        }
    }

    /// The error of one call for all of `locations` (a move to the trash): when
    /// it says "in use", the processes that use any of them are looked up.
    pub fn of_all(error: &crate::VfsError, locations: &[Location]) -> Self {
        let mut all = locations.first().map_or_else(
            || Self {
                kind: ErrorKind::of(error),
                summary: crate::plain_error::sentence(error),
                ..Self::message(&error.to_string())
            },
            |first| Self::of(error, first),
        );
        if !all.paths.is_empty() {
            all.paths = locations
                .iter()
                .filter_map(|location| match location {
                    Location::Local(path) => Some(path.clone()),
                    _ => None,
                })
                .collect();
        }
        all
    }

    /// `location` cannot be changed because a program has it, or something
    /// in it, open; the question names the programs when the system does.
    pub fn in_use(location: &Location) -> Self {
        let busy = crate::VfsError::Io {
            location: location.to_string(),
            source: std::io::ErrorKind::ResourceBusy.into(),
        };
        Self {
            kind: ErrorKind::of(&busy),
            denied: true,
            item: match location {
                Location::Local(path) => Some(path.clone()),
                _ => None,
            },
            paths: match location {
                Location::Local(path) => vec![path.clone()],
                _ => Vec::new(),
            },
            ..Self::message(&Self::in_use_text())
        }
    }

    fn in_use_text() -> String {
        crate::i18n::gettext("The file or folder is in use or locked.")
    }

    /// The same error of an item that was to replace `target`, where that is a
    /// file: then the one that is open may be either.
    pub(crate) fn or_target(mut self, target: &std::path::Path) -> Self {
        if self.lookup_possible() && target.is_file() {
            self.target = Some(target.to_owned());
        }
        self
    }

    /// The message when nobody is found to hold the item.
    fn alone(&self) -> FailureText {
        FailureText::worded(self.text.clone(), self.summary.clone())
    }

    /// Looks `path` up alone, as if the error named it.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn look_up(&mut self, path: std::path::PathBuf) {
        self.paths = vec![path];
    }

    /// The message with what `users` says about who uses the item, or the file
    /// it was to replace; that one is named, as the question names the item.
    pub(crate) fn text_with(
        &self,
        users: impl Fn(&[std::path::PathBuf]) -> Option<String>,
    ) -> String {
        let of_target = || {
            let target = self.target.as_ref()?;
            Some((users(std::slice::from_ref(target))?, target))
        };
        let found = users(&self.paths)
            .and_then(|users| Some((users, self.paths.first()?)))
            .or_else(of_target);
        match found {
            None => self.text.clone(),
            Some((users, held)) if self.denied => {
                let what = if self.item.as_ref().is_none_or(|item| item == held) {
                    Self::in_use_text()
                } else {
                    // Translators: {path} is a file that another file was to replace.
                    crate::i18n::gettext("“{path}” is in use or locked.")
                        .fill(&[("path", &held.display())])
                };
                format!("{what}\n{users}")
            }
            Some((users, _)) => format!("{}\n{users}", self.text),
        }
    }

    /// A message only (nothing to look up).
    pub fn message(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            summary: None,
            kind: ErrorKind::Message,
            denied: false,
            item: None,
            paths: Vec::new(),
            target: None,
            full: std::cell::OnceCell::new(),
        }
    }

    /// The error of a refusal by the operation policy.
    pub(crate) fn denied(denial: &crate::policy::Denial) -> Self {
        Self {
            kind: ErrorKind::Denied(std::mem::discriminant(&denial.code)),
            ..Self::message(&denial.reason)
        }
    }

    /// Whether the item may be in use by another program (a lookup is possible).
    fn lookup_possible(&self) -> bool {
        !self.paths.is_empty()
    }
}

/// How much a job may spend on looking up the programs that hold items: the
/// lookups of a job stop when the time or the number of items is used up, and
/// the later errors keep their plain text (a folder of thousands of locked
/// files must not take minutes longer).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockerBudget {
    pub time: Duration,
    pub items: usize,
}

impl Default for BlockerBudget {
    fn default() -> Self {
        Self {
            time: Duration::from_secs(2),
            items: 20,
        }
    }
}

impl std::fmt::Display for VfsErrorCompat {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.text.fmt(formatter)
    }
}

pub trait Operation: Send {
    fn kind(&self) -> JobKind;
    /// Where the job takes its items from and to, for lists of jobs.
    fn route(&self) -> Option<Route> {
        None
    }
    /// Locations that may be read or changed; `None` reserves the entire engine.
    fn locations(&self) -> Option<Vec<Location>> {
        None
    }
    /// The items a copy, move or delete was given; none for other operations.
    fn sources(&self) -> &[Location] {
        &[]
    }
    fn plan(&mut self, ctx: &JobCtx) -> Result<Plan, crate::VfsError>;
    /// The batch this job belongs to, when several were started together over
    /// archives; its "apply to all" answers then hold for all of them.
    fn batch(&self) -> Option<JobBatch> {
        None
    }
    fn run(&mut self, ctx: &mut JobCtx) -> Outcome;
    /// Gives the operation a recorder for what it does that can be undone
    /// ([`crate::undo`]); operations that cannot be undone ignore it.
    fn set_undo(&mut self, recorder: crate::undo::UndoRecorder) {
        let _ = recorder;
    }
    /// Asks the operation to keep the comments of the files it copies,
    /// moves, renames or deletes ([`crate::comments`]); the others ignore it.
    fn set_comment_sync(&mut self, sync: crate::comments::CommentSync) {
        let _ = sync;
    }
}

/// The outcome of a job that left `archive` out because it is locked: it did
/// not fail, the archive was skipped.
fn skipped_as_locked(outcome: Outcome, archive: Location) -> Outcome {
    match outcome {
        Outcome::Partial {
            errors,
            mut skipped,
            links,
        } => {
            skipped.push(archive);
            Outcome::Partial {
                errors,
                skipped,
                links,
            }
        }
        _ => Outcome::Partial {
            errors: Vec::new(),
            skipped: vec![archive],
            links: LeftOutLinks::default(),
        },
    }
}

type Reservations = Arc<(Mutex<Vec<(u64, Option<Vec<PathBuf>>)>>, Condvar)>;

/// The table every manager in the process shares.
#[cfg(not(test))]
fn reservations() -> Reservations {
    static RESERVATIONS: std::sync::OnceLock<Reservations> = std::sync::OnceLock::new();
    RESERVATIONS
        .get_or_init(|| Arc::new((Mutex::new(Vec::new()), Condvar::new())))
        .clone()
}

/// Unit tests run side by side in one process, and one whole-engine
/// reservation (archive, remote) waits until all of them are idle: each
/// manager gets its own table. `tests/job_reservations.rs` covers the shared one.
#[cfg(test)]
fn reservations() -> Reservations {
    Reservations::default()
}

/// One path resolved alone: what [`canonical_path_among`] must give too.
#[cfg(test)]
fn canonical_path(path: &Path) -> Option<PathBuf> {
    let absolute = std::path::absolute(path).ok()?;
    Some(resolve_components(PathBuf::new(), absolute.components()))
}

/// `resolved` with `components` added one by one, links followed as far as
/// the path exists.
fn resolve_components<'a>(
    mut resolved: PathBuf,
    components: impl Iterator<Item = Component<'a>>,
) -> PathBuf {
    for component in components {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::CurDir => {}
            other => {
                resolved.push(other.as_os_str());
                if let Ok(canonical) = resolved.canonicalize() {
                    resolved = canonical;
                }
            }
        }
    }
    resolved
}

/// [`canonical_path`] for one of many paths: a folder in `folders` is not
/// resolved again. The sources of a job are mostly the entries of one folder,
/// and each resolution asks the disk (minutes for 100,000 of them on Windows).
fn canonical_path_among(path: &Path, folders: &mut HashMap<PathBuf, PathBuf>) -> Option<PathBuf> {
    let absolute = std::path::absolute(path).ok()?;
    let mut components = absolute.components();
    let Some(last) = components.next_back() else {
        return Some(PathBuf::new());
    };
    let folder = components.as_path();
    let resolved = if let Some(resolved) = folders.get(folder) {
        resolved.clone()
    } else {
        let resolved = resolve_components(PathBuf::new(), folder.components());
        folders.insert(folder.to_path_buf(), resolved.clone());
        resolved
    };
    Some(resolve_components(resolved, std::iter::once(last)))
}

/// What a job reserves, sorted for [`overlaps`]; `None` for everything. A job cancelled meanwhile stops
/// looking: it gets no reservation either way.
fn reservation_paths(
    locations: Option<Vec<Location>>,
    cancel: &CancelToken,
) -> Option<Vec<PathBuf>> {
    let mut folders = HashMap::new();
    let mut paths: Vec<PathBuf> = locations?
        .into_iter()
        .map(|location| match location {
            Location::Local(path) if !cancel.is_cancelled() => {
                canonical_path_among(&path, &mut folders)
            }
            _ => None,
        })
        .collect::<Option<_>>()?;
    paths.sort_unstable();
    paths.dedup();
    Some(paths)
}

/// Whether a path of one side is a path of the other, in one or above one.
/// Both sides are sorted, so that two jobs on very many items are compared in
/// one pass.
fn overlaps(left: Option<&[PathBuf]>, right: Option<&[PathBuf]>) -> bool {
    match (left, right) {
        // An operation that reserves nothing overlaps nothing.
        (Some(paths), _) | (_, Some(paths)) if paths.is_empty() => false,
        (Some(left), Some(right)) => {
            let (mut a, mut b) = (left.iter().peekable(), right.iter().peekable());
            while let (Some(first), Some(second)) = (a.peek(), b.peek()) {
                if first.starts_with(second) || second.starts_with(first) {
                    return true;
                }
                // What is in a folder comes right after it, before all else: the
                // smaller path can have nothing in common with later ones.
                if first < second {
                    a.next();
                } else {
                    b.next();
                }
            }
            false
        }
        _ => true,
    }
}

struct Reservation {
    gate: Reservations,
    token: u64,
}

impl Reservation {
    fn acquire(
        gate: Reservations,
        locations: Option<Vec<Location>>,
        cancel: &CancelToken,
        on_wait: impl FnOnce(),
    ) -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        let paths = reservation_paths(locations, cancel);
        let mut on_wait = Some(on_wait);
        let (lock, condvar) = &*gate;
        let mut active = poison_safe_lock(lock);
        while active
            .iter()
            .any(|(_, existing)| overlaps(paths.as_deref(), existing.as_deref()))
        {
            if cancel.is_cancelled() {
                return None;
            }
            if let Some(on_wait) = on_wait.take() {
                on_wait();
            }
            active = condvar
                .wait_timeout(active, Duration::from_millis(50))
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        if cancel.is_cancelled() {
            return None;
        }
        active.push((token, paths));
        drop(active);
        Some(Self { gate, token })
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let (lock, condvar) = &*self.gate;
        poison_safe_lock(lock).retain(|(token, _)| *token != self.token);
        condvar.notify_all();
    }
}

#[derive(Clone)]
struct JobHandle {
    cancel: CancelToken,
    pause: PauseControl,
}

/// `outcome` of a job that did its work, with `error` told as well.
fn with_error(outcome: Outcome, error: Option<JobError>) -> Outcome {
    match (outcome, error) {
        (Outcome::Ok, Some(error)) => Outcome::from_results(vec![error], Vec::new()),
        (
            Outcome::Partial {
                mut errors,
                skipped,
                links,
            },
            Some(error),
        ) => {
            errors.push(error);
            Outcome::Partial {
                errors,
                skipped,
                links,
            }
        }
        (outcome, _) => outcome,
    }
}

/// How long a cancelled job waits for temporary files to be removed.
const LEFTOVER_PATIENCE: Duration = Duration::from_secs(3);

/// How many temporary files of one server are named one line each.
const LEFTOVERS_NAMED_APART: usize = 3;

/// The server of `location`: scheme and authority; empty for local files.
fn server_of(location: &Location) -> String {
    let Location::Remote { uri } = location else {
        return String::new();
    };
    let start = uri.find("://").map_or(0, |at| at + 3);
    let end = uri[start..].find('/').map_or(uri.len(), |at| start + at);
    uri[..end].to_owned()
}

/// The backend of the folder that `temp` was made in.
fn holder(registry: &VfsRegistry, temp: &Location) -> Arc<dyn crate::Vfs> {
    registry.resolve(&crate::parent_location(temp).unwrap_or_else(|| temp.clone()))
}

/// Removes `temps`, sending for each why it may still be there (`None`: it is
/// gone or was never made). A server whose connection fails is not asked
/// again.
fn sweep(
    registry: &VfsRegistry,
    temps: &[Location],
    send: &std::sync::mpsc::Sender<(usize, Option<FailureText>)>,
) {
    let mut unreachable = std::collections::HashMap::new();
    let mut asked = std::collections::HashSet::new();
    for (index, temp) in temps.iter().enumerate() {
        let server = server_of(temp);
        let reason = if let Some(reason) = unreachable.get(&server) {
            Some(FailureText::clone(reason))
        } else {
            let vfs = holder(registry, temp);
            let mut removed = vfs.remove(temp, false);
            // A connection that is gone, as of a mount that ended with its
            // server, may come back without a question.
            if removed
                .as_ref()
                .is_err_and(crate::VfsError::is_connection_error)
                && asked.insert(server.clone())
                && vfs.reconnect(temp)
            {
                removed = vfs.remove(temp, false);
            }
            match removed {
                Ok(()) => None,
                Err(error) if is_gone(vfs.as_ref(), temp, &error) => None,
                Err(error) => {
                    let lost =
                        error.is_connection_error() || matches!(error, crate::VfsError::Cancelled);
                    // Nothing may have been made at all.
                    if !lost
                        && vfs
                            .stat(temp)
                            .is_err_and(|error| is_gone(vfs.as_ref(), temp, &error))
                    {
                        None
                    } else {
                        if lost {
                            unreachable.insert(server, FailureText::of(&error));
                        }
                        Some(FailureText::of(&error))
                    }
                }
            }
        };
        if reason.is_none() {
            crate::unfinished::gone(temp);
        }
        if send.send((index, reason)).is_err() {
            return;
        }
    }
}

/// Whether `error` says that `temp` is not there. A share that went away says
/// "not found" too, on Windows: then the folder of a local path is not found
/// either. A server that lcmd talks to itself says that it is not connected.
pub(crate) fn is_gone(vfs: &dyn crate::Vfs, temp: &Location, error: &crate::VfsError) -> bool {
    error.is_not_found()
        && (!matches!(temp, Location::Local(_))
            || crate::parent_location(temp).is_none_or(|folder| vfs.stat(&folder).is_ok()))
}

/// What is said of one temporary file that stayed.
fn leftover_text() -> String {
    // Translators: {error} is why a temporary file of a copy or move could not be removed.
    crate::i18n::gettext("A temporary file could not be removed and may still be there: {error}")
}

/// Whether `error` reports one temporary file that may still be there, at its
/// location.
#[must_use]
pub fn is_leftover(error: &JobError) -> bool {
    let text = leftover_text();
    let start = text.split("{error}").next().unwrap_or_default();
    !start.is_empty() && error.message.starts_with(start)
}

/// The report of the temporary files `left` (each with why): a line each for a
/// few of a server, else one for all of them with the names below.
fn leftover_report(left: Vec<(Location, FailureText)>) -> Vec<JobError> {
    let mut servers: Vec<(String, Vec<(Location, FailureText)>)> = Vec::new();
    for (temp, reason) in left {
        let server = server_of(&temp);
        match servers.iter_mut().find(|(name, _)| *name == server) {
            Some((_, temps)) => temps.push((temp, reason)),
            None => servers.push((server, vec![(temp, reason)])),
        }
    }
    let mut errors = Vec::new();
    for (server, temps) in servers {
        if temps.len() <= LEFTOVERS_NAMED_APART {
            errors.extend(temps.into_iter().map(|(temp, reason)| JobError {
                message: reason.map(|reason| leftover_text().fill(&[("error", &reason)])),
                location: temp,
            }));
            continue;
        }
        let location = if server.is_empty() {
            crate::parent_location(&temps[0].0).unwrap_or_else(|| temps[0].0.clone())
        } else {
            Location::Remote {
                uri: server.clone(),
            }
        };
        let name = location.to_string();
        // Translators: {n} is a number of files, {server} a server or a folder; their names follow, one per line.
        let mut message = crate::i18n::ngettext(
            "{n} temporary file may still be on {server}",
            "{n} temporary files may still be on {server}",
            u64::try_from(temps.len()).unwrap_or(u64::MAX),
        )
        .fill(&[("n", &temps.len()), ("server", &name)]);
        for (temp, _) in &temps {
            message.push('\n');
            message.push_str(&temp.to_string());
        }
        errors.push(JobError {
            location,
            message: message.into(),
        });
    }
    errors
}

/// `outcome` with the temporary files the job could not remove; a cancelled
/// job says so too.
fn with_leftovers(outcome: Outcome, left: Vec<JobError>) -> Outcome {
    if left.is_empty() {
        return outcome;
    }
    match outcome {
        Outcome::Failed(message) => {
            let told = |mut told: String, of: fn(&FailureText) -> &str| {
                for error in &left {
                    // Writing to a string cannot fail.
                    let _ = write!(told, "\n{}: {}", error.location, of(&error.message));
                }
                told
            };
            Outcome::Failed(FailureText::worded(
                told(message.to_string(), |message| message),
                Some(told(message.plain().to_owned(), FailureText::plain)),
            ))
        }
        Outcome::Partial {
            mut errors,
            skipped,
            links,
        } => {
            errors.extend(left);
            Outcome::Partial {
                errors,
                skipped,
                links,
            }
        }
        _ => Outcome::from_results(left, Vec::new()),
    }
}

/// `outcome` with the changes the job stopped waiting for, so that "cancelled"
/// does not hide what may be left behind.
fn with_unfinished(outcome: Outcome, unfinished: Vec<crate::job_scope::Unfinished>) -> Outcome {
    if unfinished.is_empty() || matches!(outcome, Outcome::Failed(_)) {
        return outcome;
    }
    let (mut errors, skipped, links) = match outcome {
        Outcome::Partial {
            errors,
            skipped,
            links,
        } => (errors, skipped, links),
        _ => (Vec::new(), Vec::new(), LeftOutLinks::default()),
    };
    errors.extend(unfinished.into_iter().map(|change| {
        let message = match &change.to {
            // Translators: an item of a cancelled job; {name} is the new name, a path or address.
            Some(to) => crate::i18n::gettext(
                "The server did not answer: this may or may not have been renamed to {name}",
            )
            .fill(&[("name", to)]),
            None => crate::i18n::gettext(
                "The server did not answer: an unfinished change may be left behind",
            ),
        };
        JobError {
            location: change.location,
            message: message.into(),
        }
    }));
    Outcome::Partial {
        errors,
        skipped,
        links,
    }
}

pub struct JobManager {
    next_id: Mutex<u64>,
    registry: Arc<VfsRegistry>,
    platform: Arc<dyn PlatformServices>,
    handles: Arc<Mutex<std::collections::HashMap<JobId, JobHandle>>>,
    event_tx: Arc<EventBus>,
    conflict_policy: ConflictPolicy,
    blocker_budget: BlockerBudget,
    /// Free job slots: may go negative after the limit was lowered while more
    /// jobs were running; new jobs wait until it is positive again.
    slots: Arc<(Mutex<isize>, Condvar)>,
    /// The current limit of parallel jobs.
    parallelism: Mutex<usize>,
    reservations: Reservations,
}

#[derive(Clone)]
struct EventBus {
    primary_tx: mpsc::Sender<JobEvent>,
    subscribers: Arc<Mutex<Vec<Subscriber>>>,
}

/// Called (from any thread) after an event was queued for a subscriber.
type Wake = Arc<dyn Fn() + Send + Sync>;

struct Subscriber {
    tx: mpsc::Sender<JobEvent>,
    wake: Option<Wake>,
}

impl EventBus {
    fn new() -> (Self, mpsc::Receiver<JobEvent>) {
        let (primary_tx, primary_rx) = mpsc::channel();
        (
            Self {
                primary_tx,
                subscribers: Arc::new(Mutex::new(Vec::new())),
            },
            primary_rx,
        )
    }

    fn subscribe(&self, wake: Option<Wake>) -> mpsc::Receiver<JobEvent> {
        let (tx, rx) = mpsc::channel();
        poison_safe_lock(&self.subscribers).push(Subscriber { tx, wake });
        rx
    }

    fn send(&self, event: &JobEvent) {
        let _ = self.primary_tx.send(event.clone());
        for subscriber in poison_safe_lock(&self.subscribers).iter() {
            if subscriber.tx.send(event.clone()).is_ok()
                && let Some(wake) = &subscriber.wake
            {
                wake();
            }
        }
    }
}

impl JobManager {
    pub fn new(parallelism: usize) -> Self {
        Self::with_services(
            parallelism,
            Arc::new(VfsRegistry::default()),
            Arc::new(crate::BasicPlatform),
        )
    }

    pub fn with_services(
        parallelism: usize,
        registry: Arc<VfsRegistry>,
        platform: Arc<dyn PlatformServices>,
    ) -> Self {
        let (event_tx, _event_rx) = EventBus::new();
        Self {
            next_id: Mutex::new(1),
            registry,
            platform,
            handles: Arc::new(Mutex::new(std::collections::HashMap::new())),
            event_tx: Arc::new(event_tx),
            conflict_policy: ConflictPolicy::Ask,
            blocker_budget: BlockerBudget::default(),
            slots: Arc::new((
                Mutex::new(isize::try_from(parallelism.max(1)).unwrap_or(isize::MAX)),
                Condvar::new(),
            )),
            parallelism: Mutex::new(parallelism.max(1)),
            reservations: reservations(),
        }
    }

    /// How many jobs may run at once.
    pub fn parallelism(&self) -> usize {
        *poison_safe_lock(&self.parallelism)
    }

    /// Changes how many jobs run at once. Running jobs are not interrupted;
    /// queued ones start as slots free up.
    pub fn set_parallelism(&self, parallelism: usize) {
        let parallelism = parallelism.max(1);
        let mut current = poison_safe_lock(&self.parallelism);
        let delta = isize::try_from(parallelism).unwrap_or(isize::MAX)
            - isize::try_from(*current).unwrap_or(isize::MAX);
        *current = parallelism;
        let (lock, condvar) = &*self.slots;
        *poison_safe_lock(lock) += delta;
        condvar.notify_all();
    }

    /// The budget each later job gets for naming the programs that hold items.
    pub fn set_blocker_budget(&mut self, budget: BlockerBudget) {
        self.blocker_budget = budget;
    }

    pub fn set_conflict_policy(&mut self, policy: ConflictPolicy) {
        self.conflict_policy = policy;
    }

    pub fn subscribe(&self) -> mpsc::Receiver<JobEvent> {
        self.event_tx.subscribe(None)
    }

    /// Like [`Self::subscribe`], and calls `wake` (on the thread that sent the
    /// event) after each event is queued, so that a UI loop can sleep until
    /// there is something to read instead of polling.
    pub fn subscribe_with_wake(
        &self,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> mpsc::Receiver<JobEvent> {
        self.event_tx.subscribe(Some(Arc::new(wake)))
    }

    pub fn enqueue(&self, mut operation: Box<dyn Operation>) -> JobId {
        let mut id = poison_safe_lock(&self.next_id);
        let job_id = *id;
        *id += 1;
        drop(id);
        let cancel = CancelToken::default();
        let pause = PauseControl::default();
        poison_safe_lock(&self.handles).insert(
            job_id,
            JobHandle {
                cancel: cancel.clone(),
                pause: pause.clone(),
            },
        );
        let kind = operation.kind();
        let locations = operation.locations();
        let registry = self.registry.clone();
        let platform = self.platform.clone();
        let event_tx = self.event_tx.clone();
        let conflict_policy = self.conflict_policy;
        let blocker_budget = self.blocker_budget;
        let handles = self.handles.clone();
        let slots = self.slots.clone();
        let gate = self.reservations.clone();

        let _ = thread::Builder::new()
            .name(format!("lcmd-job-{job_id}"))
            .spawn(move || {
                let (slot_lock, slot_condvar) = &*slots;
                let mut available = poison_safe_lock(slot_lock);
                while *available <= 0 && !cancel.is_cancelled() {
                    available = slot_condvar
                        .wait_timeout(available, Duration::from_millis(50))
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .0;
                }
                if cancel.is_cancelled() {
                    drop(available);
                    event_tx.send(&JobEvent::State {
                        id: job_id,
                        state: JobState::Finished(Outcome::Cancelled),
                    });
                    poison_safe_lock(&handles).remove(&job_id);
                    return;
                }
                *available -= 1;
                drop(available);
                let state = |state| event_tx.send(&JobEvent::State { id: job_id, state });
                state(JobState::Preparing);
                let Some(_reservation) = Reservation::acquire(gate, locations, &cancel, || {
                    state(JobState::Queued);
                }) else {
                    event_tx.send(&JobEvent::State {
                        id: job_id,
                        state: JobState::Finished(Outcome::Cancelled),
                    });
                    poison_safe_lock(&handles).remove(&job_id);
                    let mut available = poison_safe_lock(slot_lock);
                    *available += 1;
                    slot_condvar.notify_one();
                    return;
                };
                // What a backend leaves behind when this job is cancelled.
                let scope = crate::job_scope::enter(cancel.clone());
                let mut ctx = JobCtx {
                    id: job_id,
                    cancel,
                    pause,
                    registry: Arc::new(registry.for_job()),
                    platform,
                    conflict_policy,
                    event_tx: event_tx.clone(),
                    progress: Mutex::new(JobProgress::default()),
                    started: Instant::now(),
                    started_bytes: 0,
                    batch: operation.batch().unwrap_or_default(),
                    names: Mutex::default(),
                    tried: Mutex::default(),
                    left_locked: Mutex::default(),
                    declined: Mutex::new(Vec::new()),
                    efs_declined: std::sync::atomic::AtomicBool::new(false),
                    blocker_budget: Mutex::new(blocker_budget),
                    counting: Mutex::default(),
                    aborted: std::sync::atomic::AtomicBool::new(false),
                    report_despite_cancel: std::sync::atomic::AtomicBool::new(false),
                    leftovers: Mutex::default(),
                    set_aside: Mutex::default(),
                    to_sync: Mutex::default(),
                    replaced: Mutex::default(),
                    shown_paths: Mutex::default(),
                    staged: None,
                    owners: OnceLock::new(),
                    target_folders: crate::fileops::ops::TargetFolders::default(),
                };
                event_tx.send(&JobEvent::State {
                    id: job_id,
                    state: JobState::Scanning,
                });
                let plan = operation.plan(&ctx);
                let plan = match plan {
                    Ok(plan) => plan,
                    // Left out as locked: reported by the run's end below.
                    Err(_) if ctx.left_locked().is_some() => Plan::default(),
                    Err(error) => {
                        let outcome = if ctx.cancel.is_cancelled() {
                            Outcome::Cancelled
                        } else {
                            Outcome::Failed(ctx.shown_failure(FailureText::of(&error)))
                        };
                        event_tx.send(&JobEvent::State {
                            id: job_id,
                            state: JobState::Finished(outcome),
                        });
                        poison_safe_lock(&handles).remove(&job_id);
                        let mut available = poison_safe_lock(slot_lock);
                        *available += 1;
                        slot_condvar.notify_one();
                        return;
                    }
                };
                ctx.set_progress(JobProgress {
                    files_total: plan.files,
                    bytes_total: plan.bytes,
                    ..JobProgress::default()
                });
                event_tx.send(&JobEvent::State {
                    id: job_id,
                    state: JobState::Running,
                });
                let outcome = if ctx.cancel.is_cancelled() {
                    Outcome::Cancelled
                } else if ctx.left_locked().is_some() {
                    Outcome::Ok
                } else {
                    operation.run(&mut ctx)
                };
                // Before anything is said to have succeeded.
                let unsynced = crate::fileops::ops::replacing::settle(&ctx);
                let outcome = with_error(outcome, unsynced);
                let refused = ctx.owners.get().and_then(Option::as_ref);
                let outcome = with_error(outcome, refused.and_then(Owners::take_refused));
                let outcome = match ctx.left_locked() {
                    Some(archive) => skipped_as_locked(outcome, archive),
                    None => outcome,
                };
                // The last word on how many entries got another name.
                if ctx.names().changed() > 0 {
                    ctx.publish_progress();
                }
                let outcome = if ctx.cancel.is_cancelled() && !ctx.reports_despite_cancel() {
                    Outcome::Cancelled
                } else {
                    outcome
                };
                // Cancelled, skipped or aborted: what is left of the failed
                // attempts goes once the server answers again.
                let mut left = ctx.leftover_errors();
                let unfinished = scope.scope().take_unfinished();
                left.retain(|error| {
                    !unfinished
                        .iter()
                        .any(|change| change.location == error.location)
                });
                left.extend(ctx.set_aside_errors());
                let outcome = with_unfinished(with_leftovers(outcome, left), unfinished);
                let outcome = ctx.shown_outcome(outcome);
                event_tx.send(&JobEvent::State {
                    id: job_id,
                    state: JobState::Finished(outcome),
                });
                poison_safe_lock(&handles).remove(&job_id);
                let mut available = poison_safe_lock(slot_lock);
                *available += 1;
                slot_condvar.notify_one();
            });
        let _ = kind;
        job_id
    }

    pub fn submit<T: Operation + 'static>(&self, operation: T) -> JobId {
        self.enqueue(Box::new(operation))
    }

    pub fn cancel(&self, id: JobId) {
        if let Some(handle) = poison_safe_lock(&self.handles).get(&id) {
            handle.cancel.cancel();
            handle.pause.resume();
        }
    }

    pub fn pause(&self, id: JobId) {
        if let Some(handle) = poison_safe_lock(&self.handles).get(&id) {
            handle.pause.pause();
            self.event_tx.send(&JobEvent::State {
                id,
                state: JobState::Paused,
            });
        }
    }

    pub fn resume(&self, id: JobId) {
        if let Some(handle) = poison_safe_lock(&self.handles).get(&id) {
            handle.pause.resume();
            self.event_tx.send(&JobEvent::State {
                id,
                state: JobState::Running,
            });
        }
    }

    /// The number of jobs whose thread has not finished its work, known
    /// without reading events.
    pub fn unfinished(&self) -> usize {
        poison_safe_lock(&self.handles).len()
    }

    pub fn cancel_all(&self) {
        for handle in poison_safe_lock(&self.handles).values() {
            handle.cancel.cancel();
            handle.pause.resume();
        }
    }
}

#[cfg(test)]
mod reservation_path_tests {
    use super::*;

    proptest::proptest! {
        /// The one pass finds what comparing each with each finds.
        #[test]
        fn overlap_is_found_in_one_pass(
            left in proptest::collection::vec("/[a.-]{1,2}(/[a.-]{1,2}){0,2}", 1..6),
            right in proptest::collection::vec("/[a.-]{1,2}(/[a.-]{1,2}){0,2}", 1..6),
        ) {
            let sorted = |paths: &[String]| {
                let mut paths: Vec<_> = paths.iter().map(PathBuf::from).collect();
                paths.sort_unstable();
                paths
            };
            let (left, right) = (sorted(&left), sorted(&right));
            let each = left
                .iter()
                .any(|a| right.iter().any(|b| a.starts_with(b) || b.starts_with(a)));
            proptest::prop_assert_eq!(overlaps(Some(&left), Some(&right)), each);
        }
    }

    #[test]
    fn paths_of_one_folder_resolve_as_each_alone_would() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir_all(real.join("sub")).unwrap();
        std::fs::write(real.join("file"), b"x").unwrap();
        #[cfg_attr(not(unix), expect(unused_mut))]
        let mut paths = vec![
            real.join("file"),
            real.join("sub"),
            real.join("missing"),
            real.join("missing/deeper"),
            real.join("sub/../file"),
            real.join("sub/.."),
            dir.path().to_path_buf(),
        ];
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            std::os::unix::fs::symlink(real.join("file"), real.join("file-link")).unwrap();
            paths.extend([
                link.clone(),
                link.join("file"),
                link.join("file-link"),
                link.join("sub/../file"),
            ]);
        }
        let mut folders = HashMap::new();
        for path in &paths {
            assert_eq!(
                canonical_path_among(path, &mut folders),
                canonical_path(path),
                "{}",
                path.display()
            );
        }
        assert_eq!(
            canonical_path_among(&real.join("sub"), &mut folders),
            canonical_path(&real.join("sub"))
        );
    }
}
