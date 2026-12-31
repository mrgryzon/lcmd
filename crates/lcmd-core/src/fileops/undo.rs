//! Undo of file operations: a journal of what finished jobs really did, and the
//! [`Undo`] operation that reverses the newest entry.
//!
//! Operations record reversible [`Step`]s into an [`UndoRecorder`] as they happen
//! (only the steps that really took place, so a cancelled or partly failed job
//! journals what it finished). When the job ends, the application files the
//! recorded steps in a [`Journal`]. The journal lives in memory only: it is not
//! saved across restarts, holds at most [`HISTORY_LIMIT`] operations, and belongs to
//! one window, so only what was done in it can be undone.
//!
//! What is undoable:
//!
//! - a rename or move: the item goes back to where it was ([`Step::Moved`]);
//! - a move to the trash: the item is restored from the trash, found by the id the
//!   trash gave it ([`Step::Trashed`]);
//! - a new folder, new file, link or copy: what was created goes to the trash
//!   ([`Step::Created`]), never deleted for good.
//!
//! Not undoable: a permanent delete, anything that replaced existing data (the old
//! data is gone; older steps that left something at that place go too,
//! [`Journal::forget_replaced`]), attribute changes, archive operations, checksum files, a
//! restore or a move out of the trash. Such
//! operations record no step for the part they cannot reverse. A restore or
//! a move out of the trash is still filed, as an entry without steps
//! ([`Action::TrashExit`]): Undo says that it cannot be reversed instead of
//! going on to the operation before it unannounced. The steps that moved those
//! items to the trash go from the journal ([`Journal::forget_trashed`]): there is
//! nothing left for them to restore.
//!
//! Nothing is reversed blindly: another program may have changed things since. Before
//! a step runs, the item is checked at its new place (same kind, and for files the
//! same size and modification time; for what a copy or "new folder" created, the same
//! tree). A step that no longer applies is dropped with a reason; one that fails on
//! an error, such as a full or failing disk, says so and stays for one more try.
//! When it fails again it is dropped, so that a step that always fails does not
//! block the older entries. A step that finds
//! the original place taken asks the usual conflict question, so nothing is
//! overwritten without an answer; one given for all holds for the steps that follow.
//!
//! Redo does not exist.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::entry::{Entry, EntryKind};
use crate::i18n::{Fill, gettext};
use crate::jobs::FailureText;
use crate::jobs::{JobCtx, JobError, JobKind, Operation, Outcome, Plan, Route};
use crate::location::Location;
use crate::ops::Remembered;
use crate::policy::{Denial, DenialCode};
use crate::trash::{self, APP_TRASH_PATH};
use crate::vfs::{CancelToken, TrashArrivals, Vfs};
use crate::{PropertyValue, VfsError, VfsRegistry};

/// How many operations the journal remembers.
pub const HISTORY_LIMIT: usize = 20;

/// The most entries below a created folder that are remembered to recognise it
/// later; a larger copy is not undoable (comparing it would be as slow as copying).
pub const TREE_LIMIT: usize = 5000;

/// What kind of operation a journal entry reverses; the application words the
/// menu item from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Move,
    Rename,
    Trash,
    Copy,
    NewFolder,
    NewFile,
    Link,
    /// A multi-rename batch, undone by the multi-rename tool's own log.
    MultiRename,
    /// Items were restored or moved out of the trash, which cannot be undone.
    TrashExit,
}

/// What an item looked like when the journal last saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    kind: StampKind,
    size: Option<u64>,
    modified: Option<SystemTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum StampKind {
    File,
    Dir,
    Symlink(OsString),
    Special,
}

impl Stamp {
    /// The stamp of an item that was not looked at: those of a multi-rename are
    /// checked by the undo of [`crate::rename`], which does not use stamps.
    const fn unread() -> Self {
        Self {
            kind: StampKind::Special,
            size: None,
            modified: None,
        }
    }

    /// The stamp of `entry`. Files are compared by size and modification time,
    /// links by their target, folders by kind only (their own size and time
    /// change whenever something inside them does).
    #[must_use]
    pub fn of(entry: &Entry) -> Self {
        match &entry.kind {
            EntryKind::File => Self {
                kind: StampKind::File,
                size: entry.size,
                modified: entry.modified,
            },
            EntryKind::Dir => Self {
                kind: StampKind::Dir,
                size: None,
                modified: None,
            },
            EntryKind::Symlink { target, .. } => Self {
                kind: StampKind::Symlink(target.clone()),
                size: None,
                modified: None,
            },
            EntryKind::Special => Self {
                kind: StampKind::Special,
                size: None,
                modified: None,
            },
        }
    }
}

/// An item and everything below it, to recognise it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tree {
    root: Stamp,
    /// Entries below the root by relative path, sorted.
    below: Vec<(PathBuf, Stamp)>,
}

impl Tree {
    /// Reads the tree at `location`; `Ok(None)` when it has more than
    /// [`TREE_LIMIT`] entries below it.
    ///
    /// # Errors
    ///
    /// The error of the file system when the root cannot be read.
    pub fn read(
        vfs: &dyn Vfs,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<Option<Self>, VfsError> {
        let root = vfs.stat_with_cancel(location, cancel)?;
        let mut below = Vec::new();
        if root.is_dir() {
            let mut pending = vec![(location.clone(), PathBuf::new())];
            while let Some((folder, relative)) = pending.pop() {
                let mut overflow = false;
                vfs.read_dir(&folder, cancel, &mut |entries| {
                    for entry in entries {
                        let path = relative.join(&entry.name);
                        if entry.is_dir() {
                            pending.push((entry.location.clone(), path.clone()));
                        }
                        below.push((path, Stamp::of(&entry)));
                    }
                    overflow |= below.len() > TREE_LIMIT;
                })?;
                if overflow {
                    return Ok(None);
                }
            }
            below.sort_by(|left, right| left.0.cmp(&right.0));
        }
        Ok(Some(Self {
            root: Stamp::of(&root),
            below,
        }))
    }
}

/// One reversible thing a job did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// `from` was moved or renamed to `to`; undo moves it back.
    Moved {
        from: Location,
        to: Location,
        stamp: Stamp,
    },
    /// `original` was moved to the trash, where it is `item` (a location in the
    /// trash, named by the id the trash gave it); undo restores it.
    Trashed { original: Location, item: Location },
    /// `location` was created (new folder, file, link or copy); undo moves it to
    /// the trash if it is still what was created.
    Created { location: Location, tree: Tree },
}

impl Step {
    /// Where the item is now and where undoing the step takes it.
    fn route(&self) -> (Location, Location) {
        match self {
            Self::Moved { from, to, .. } => (to.clone(), from.clone()),
            Self::Trashed { original, .. } => (trash::root(), original.clone()),
            Self::Created { location, .. } => (location.clone(), trash::root()),
        }
    }

    /// The locations the step touches, for reserving them while it runs.
    fn locations(&self) -> Vec<Location> {
        let mut locations = Vec::new();
        let mut add = |location: &Location| {
            locations.push(location.clone());
            if let Some(parent) = crate::parent_location(location) {
                locations.push(parent);
            }
        };
        match self {
            Self::Moved { from, to, .. } => {
                add(from);
                add(to);
            }
            Self::Trashed { original, .. } => add(original),
            Self::Created { location, .. } => add(location),
        }
        locations
    }
}

#[derive(Default)]
struct Recording {
    action: Option<Action>,
    steps: Vec<Step>,
    left_trash: bool,
    /// The items that are not in the trash any more.
    gone: Vec<Location>,
    /// The locations whose existing item was replaced.
    replaced: Vec<Location>,
}

/// Collects the steps of a running job. Clones share the recording; the job
/// records into one, the application takes the steps out when the job ends.
#[derive(Clone, Default)]
pub struct UndoRecorder {
    recording: Arc<Mutex<Recording>>,
}

impl std::fmt::Debug for UndoRecorder {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("UndoRecorder")
    }
}

/// Whether the location is one the journal reverses: archive members and virtual
/// folders are not (archive operations are not undoable), nor is the trash (a
/// move out of it restores the item, and nothing can be moved back into it).
fn reversible(location: &Location) -> bool {
    !matches!(
        location,
        Location::Archive { .. } | Location::Virtual { .. }
    ) && !trash::is_trash(location)
}

/// The step for `from` having been moved to `to`, read at its new place now;
/// `None` when either is not reversible or `to` cannot be read.
#[must_use]
pub fn moved_step(registry: &VfsRegistry, from: &Location, to: &Location) -> Option<Step> {
    if !reversible(from) || !reversible(to) {
        return None;
    }
    let entry = registry.resolve(to).stat(to).ok()?;
    Some(Step::Moved {
        from: from.clone(),
        to: to.clone(),
        stamp: Stamp::of(&entry),
    })
}

/// The step for `location` having just been created; `None` for a location that
/// is not local, cannot be read or holds more than [`TREE_LIMIT`] entries.
#[must_use]
pub fn created_step(
    registry: &VfsRegistry,
    cancel: &CancelToken,
    location: &Location,
) -> Option<Step> {
    if !matches!(location, Location::Local(_)) {
        return None;
    }
    let vfs = registry.resolve(location);
    let tree = Tree::read(vfs.as_ref(), location, cancel).ok()??;
    Some(Step::Created {
        location: location.clone(),
        tree,
    })
}

impl UndoRecorder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn push(&self, action: Action, step: Step) {
        let mut recording = self
            .recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        recording.action.get_or_insert(action);
        recording.steps.push(step);
    }

    /// Records that `from` was moved to `to` (it is read at its new place now).
    pub fn moved(&self, ctx: &JobCtx, from: &Location, to: &Location) {
        if let Some(step) = moved_step(&ctx.registry, from, to) {
            self.push(Action::Move, step);
        }
    }

    /// Records that `location` was created. Only local items are recorded: undo
    /// moves them to the trash. Nothing is recorded for a tree that is too large.
    pub fn created(&self, ctx: &JobCtx, action: Action, location: &Location) {
        if let Some(step) = created_step(&ctx.registry, &ctx.cancel, location) {
            self.push(action, step);
        }
    }

    /// Records that `location` was created after the entry that was there was
    /// renamed to `aside`: undo trashes what was created, then renames the old
    /// entry back. Nothing is recorded unless both can be reversed.
    pub fn created_after_renaming(
        &self,
        ctx: &JobCtx,
        action: Action,
        location: &Location,
        aside: &Location,
    ) {
        if let (Some(old), Some(new)) = (
            moved_step(&ctx.registry, location, aside),
            created_step(&ctx.registry, &ctx.cancel, location),
        ) {
            self.push(action, old);
            self.push(action, new);
        }
    }

    /// Records that `from` was moved to `to` after the entry that was there
    /// was renamed to `aside`: undo moves `to` back, then renames the old
    /// entry back. Nothing is recorded unless both can be reversed.
    pub fn moved_after_renaming(
        &self,
        ctx: &JobCtx,
        from: &Location,
        to: &Location,
        aside: &Location,
    ) {
        if let (Some(old), Some(new)) = (
            moved_step(&ctx.registry, to, aside),
            moved_step(&ctx.registry, from, to),
        ) {
            self.push(Action::Move, old);
            self.push(Action::Move, new);
        }
    }

    /// Records that something was restored or moved out of the trash: `gone` are
    /// the items that are not there any more (a folder of which something was
    /// left out still is).
    pub fn left_trash(&self, gone: impl IntoIterator<Item = Location>) {
        let mut recording = self
            .recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        recording.left_trash = true;
        recording.gone.extend(gone);
    }

    /// The items recorded as gone from the trash, for
    /// [`Journal::forget_trashed`]; empties that part of the recording.
    #[must_use]
    pub fn take_gone(&self) -> Vec<Location> {
        let mut recording = self
            .recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut recording.gone)
    }

    /// Records the locations whose existing item the job replaced.
    pub fn replaced(&self, locations: impl IntoIterator<Item = Location>) {
        let mut recording = self
            .recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        recording.replaced.extend(locations);
    }

    /// The replaced locations, for [`Journal::forget_replaced`]; empties that
    /// part of the recording.
    #[must_use]
    pub fn take_replaced(&self) -> Vec<Location> {
        let mut recording = self
            .recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut recording.replaced)
    }

    /// [`Self::left_trash`] when one of the `sources` of a finished move was in
    /// the trash and is not there any more.
    pub fn moved_from_trash(&self, ctx: &JobCtx, sources: &[Location]) {
        let gone: Vec<Location> = sources
            .iter()
            .filter(|source| trash::is_trash(source))
            .filter(|source| {
                let found = ctx.registry.resolve(source).stat(source);
                matches!(found, Err(VfsError::NotFound { .. }))
            })
            .cloned()
            .collect();
        if !gone.is_empty() {
            self.left_trash(gone);
        }
    }

    /// Records the renames of a multi-rename, old and new path.
    pub fn multi_renamed(&self, changes: &[(PathBuf, PathBuf)]) {
        for (from, to) in changes {
            self.push(
                Action::MultiRename,
                Step::Moved {
                    from: Location::local(from),
                    to: Location::local(to),
                    stamp: Stamp::unread(),
                },
            );
        }
    }

    /// What was recorded as moved or renamed so far: from and to.
    #[must_use]
    pub fn moves(&self) -> Vec<(Location, Location)> {
        let recording = self
            .recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        recording
            .steps
            .iter()
            .filter_map(|step| match step {
                Step::Moved { from, to, .. } => Some((from.clone(), to.clone())),
                _ => None,
            })
            .collect()
    }

    /// Records a move to the trash.
    pub fn trashed(&self, original: &Location, item: &Location) {
        self.push(
            Action::Trash,
            Step::Trashed {
                original: original.clone(),
                item: item.clone(),
            },
        );
    }

    /// The recorded steps and the action they belong to; empties the recording.
    #[must_use]
    pub fn take(&self) -> Option<(Action, Vec<Step>)> {
        let mut recording = self
            .recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let steps = std::mem::take(&mut recording.steps);
        let left_trash = std::mem::take(&mut recording.left_trash);
        let Some(action) = recording.action.take() else {
            return left_trash.then(|| (Action::TrashExit, Vec::new()));
        };
        if steps.is_empty() {
            return None;
        }
        // A move inside one folder is a rename.
        let action = if action == Action::Move
            && steps.iter().all(|step| match step {
                Step::Moved { from, to, .. } => {
                    crate::parent_location(from) == crate::parent_location(to)
                }
                _ => false,
            }) {
            Action::Rename
        } else {
            action
        };
        Some((action, steps))
    }
}

/// Finds the trash items that deleting `sources` created. Take it before the
/// delete, then [`TrashWatch::record`] after it: an item counts only when it was not
/// there before and its original path is the source, so older copies of the same
/// name are never mistaken for it. Where the trash can tell what arrived
/// ([`Vfs::watch_trash`]) its size does not matter.
pub struct TrashWatch(Seen);

enum Seen {
    Arrivals(TrashArrivals),
    /// The ids in the trash before the delete.
    Listed(HashSet<Location>),
}

impl TrashWatch {
    /// `None` when the trash can neither tell what arrives nor be listed (the
    /// delete is then not undoable).
    pub fn before(ctx: &JobCtx, sources: &[Location]) -> Option<Self> {
        let paths: Vec<PathBuf> = sources
            .iter()
            .filter_map(|source| match source {
                Location::Local(path) => Some(path.clone()),
                _ => None,
            })
            .collect();
        let root = trash::root();
        Some(Self(
            match ctx.registry.resolve(&root).watch_trash(&paths) {
                Some(arrivals) => Seen::Arrivals(arrivals),
                None => Seen::Listed(
                    list_trash(ctx)?
                        .into_iter()
                        .map(|entry| entry.location)
                        .collect(),
                ),
            },
        ))
    }

    /// Records a [`Step::Trashed`] for every source that is now a new item.
    pub fn record(self, ctx: &JobCtx, recorder: &UndoRecorder, sources: &[Location]) {
        let fresh: Vec<(PathBuf, Location)> = match self.0 {
            Seen::Arrivals(arrivals) => arrivals(),
            Seen::Listed(before) => {
                let Some(after) = list_trash(ctx) else {
                    return;
                };
                after
                    .into_iter()
                    .filter(|entry| !before.contains(&entry.location))
                    .filter_map(|entry| match entry.extra.get(APP_TRASH_PATH) {
                        Some(PropertyValue::Text(path)) => {
                            Some((PathBuf::from(&**path), entry.location.clone()))
                        }
                        _ => None,
                    })
                    .collect()
            }
        };
        for (source, item) in trashed_items(sources, &fresh) {
            recorder.trashed(source, item);
        }
    }
}

/// Pairs each source with the item of `fresh` (original path, item) it became.
/// Indexed: a search of `fresh` per source kept a delete of 20,000 files busy
/// long after they were gone.
fn trashed_items<'a>(
    sources: &'a [Location],
    fresh: &'a [(PathBuf, Location)],
) -> Vec<(&'a Location, &'a Location)> {
    let mut by_path = HashMap::new();
    let mut by_name: HashMap<_, Vec<&(PathBuf, Location)>> = HashMap::new();
    for found in fresh {
        by_path.entry(found.0.as_path()).or_insert(&found.1);
        by_name.entry(found.0.file_name()).or_default().push(found);
    }
    sources
        .iter()
        .filter_map(|source| {
            let Location::Local(path) = source else {
                return None;
            };
            let item = by_path.get(path.as_path()).copied().or_else(|| {
                by_name
                    .get(&path.file_name())?
                    .iter()
                    .find(|(original, _)| same_path(original, path))
                    .map(|(_, item)| item)
            })?;
            Some((source, item))
        })
        .collect()
}

fn list_trash(ctx: &JobCtx) -> Option<Vec<Entry>> {
    let root = trash::root();
    let mut entries = Vec::new();
    ctx.registry
        .resolve(&root)
        .read_dir(&root, &ctx.cancel, &mut |batch| entries.extend(batch))
        .ok()?;
    Some(entries)
}

/// Whether `left` and `right` name the same path: equal, or the same name in
/// folders that resolve to one (the trash may record a resolved folder).
fn same_path(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    let resolved = |path: &Path| path.parent().and_then(|parent| parent.canonicalize().ok());
    left.file_name() == right.file_name()
        && resolved(left).is_some()
        && resolved(left) == resolved(right)
}

/// A recorded operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalEntry {
    pub id: u64,
    pub action: Action,
    pub steps: Vec<Step>,
    /// The steps that failed once: the next failure removes them.
    failed: Vec<Step>,
    /// A step left without being undone.
    lost: bool,
}

impl JournalEntry {
    /// Whether this is the entry of the multi-rename `changes` (old and new paths).
    #[must_use]
    pub fn is_multi_rename(&self, changes: &[(PathBuf, PathBuf)]) -> bool {
        self.action == Action::MultiRename
            && self.steps.len() == changes.len()
            && self.steps.iter().zip(changes).all(|(step, (from, to))| {
                matches!(
                    step,
                    Step::Moved { from: Location::Local(old), to: Location::Local(new), .. }
                        if old == from && new == to
                )
            })
    }

    /// How many items the entry reverses.
    #[must_use]
    pub fn items(&self) -> usize {
        self.steps.len()
    }
}

/// What happened to one step of an undo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    /// Not reached (the job was cancelled first): stays in the journal.
    Pending,
    Done,
    /// Cannot apply any more (changed, gone, not allowed): removed from the
    /// journal.
    Dropped,
    /// Left for later by the user's answer: stays in the journal.
    Kept,
    /// Failed on an error: stays in the journal, unless it failed before.
    Failed,
}

/// The per-step results of an [`Undo`], shared with the application.
#[derive(Clone, Default)]
pub struct UndoReport {
    steps: Arc<[Step]>,
    states: Arc<Mutex<Vec<StepState>>>,
}

impl UndoReport {
    fn set(&self, index: usize, state: StepState) {
        let mut states = self
            .states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = states.get_mut(index) {
            *slot = state;
        }
    }

    /// The steps the undo was started with, in the order of [`Self::states`]. The
    /// journal may have fewer by now ([`Journal::forget_trashed`]).
    #[must_use]
    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    #[must_use]
    pub fn states(&self) -> Vec<StepState> {
        self.states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// The history of undoable operations, newest last.
#[derive(Debug, Default)]
pub struct Journal {
    entries: VecDeque<JournalEntry>,
    next_id: u64,
    /// The newest entries that left because all of them was undone.
    undone: VecDeque<u64>,
}

impl Journal {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Files an operation; the oldest entry goes when the history is full.
    /// Returns the entry's id, `None` for an empty step list (except of
    /// [`Action::TrashExit`], of which one in a row is enough).
    pub fn push(&mut self, action: Action, steps: Vec<Step>) -> Option<u64> {
        if action == Action::TrashExit {
            if self.last().is_some_and(|entry| entry.action == action) {
                return None;
            }
        } else if steps.is_empty() {
            return None;
        }
        self.next_id += 1;
        let id = self.next_id;
        self.entries.push_back(JournalEntry {
            id,
            action,
            steps,
            failed: Vec::new(),
            lost: false,
        });
        while self.entries.len() > HISTORY_LIMIT {
            self.entries.pop_front();
        }
        Some(id)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The entry the next undo reverses.
    #[must_use]
    pub fn last(&self) -> Option<&JournalEntry> {
        self.entries.back()
    }

    /// Whether the entry `id`, no longer in the journal, left it because all
    /// of it was undone, and not because it can no longer be. Only the newest
    /// [`HISTORY_LIMIT`] such entries are known.
    #[must_use]
    pub fn was_undone(&self, id: u64) -> bool {
        self.undone.contains(&id)
    }

    /// Removes the entry at `index`, of which nothing is left to undo.
    fn finish(&mut self, index: usize) {
        if let Some(entry) = self.entries.remove(index)
            && !entry.lost
        {
            self.undone.push_back(entry.id);
            while self.undone.len() > HISTORY_LIMIT {
                self.undone.pop_front();
            }
        }
    }

    /// The id of the newest entry of `action`. Ids only grow, so they also say
    /// whether something was filed after a given moment.
    #[must_use]
    pub fn newest(&self, action: Action) -> Option<u64> {
        let entry = self
            .entries
            .iter()
            .rev()
            .find(|entry| entry.action == action);
        entry.map(|entry| entry.id)
    }

    /// The entry `id`, while it is in the journal.
    #[must_use]
    pub fn entry(&self, id: u64) -> Option<&JournalEntry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    /// After an undo of the multi-rename `changes`: of its entry only the steps of
    /// `left`, what is still renamed, stay; without any the entry goes.
    pub fn settle_multi_rename(
        &mut self,
        changes: &[(PathBuf, PathBuf)],
        left: &[(PathBuf, PathBuf)],
    ) {
        let Some(index) = self.multi_rename(changes) else {
            return;
        };
        let recorder = UndoRecorder::new();
        recorder.multi_renamed(left);
        match recorder.take() {
            Some((_, steps)) => self.entries[index].steps = steps,
            None => self.finish(index),
        }
    }

    /// Removes the entry of the multi-rename `changes`, whose undo failed and
    /// is not offered again.
    pub fn give_up_multi_rename(&mut self, changes: &[(PathBuf, PathBuf)]) {
        if let Some(index) = self.multi_rename(changes) {
            self.entries.remove(index);
        }
    }

    fn multi_rename(&self, changes: &[(PathBuf, PathBuf)]) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|entry| entry.is_multi_rename(changes))
    }

    /// Removes the newest entry when it has `action`.
    pub fn forget_last(&mut self, action: Action) {
        if self
            .entries
            .back()
            .is_some_and(|entry| entry.action == action)
        {
            self.entries.pop_back();
        }
    }

    /// Drops the steps that moved the trash items `gone` to the trash: something
    /// else took them out, so there is nothing to restore. An entry left without
    /// steps goes. Returns whether the journal changed.
    pub fn forget_trashed(&mut self, gone: &[Location]) -> bool {
        let gone: HashSet<&Location> = gone.iter().collect();
        let mut changed = false;
        self.entries.retain_mut(|entry| {
            let before = entry.steps.len();
            entry
                .steps
                .retain(|step| !matches!(step, Step::Trashed { item, .. } if gone.contains(item)));
            let dropped = entry.steps.len() != before;
            changed |= dropped;
            entry.lost |= dropped;
            !(dropped && entry.steps.is_empty())
        });
        changed
    }

    /// Drops the steps whose result is at or below one of `replaced`, or is a
    /// new folder with one of them inside: what they left there is gone, and
    /// reversing them would take away what took its place. Call it before the
    /// steps of the replacing job are filed. An entry left without steps goes,
    /// and so does a multi-rename of which one step is concerned, as its own
    /// undo knows it only whole. Returns whether the journal changed.
    pub fn forget_replaced(&mut self, replaced: &[Location]) -> bool {
        let replaced: HashSet<Location> = replaced.iter().cloned().collect();
        let mut holding = HashSet::new();
        for location in &replaced {
            let mut folder = crate::parent_location(location);
            while let Some(current) = folder {
                folder = crate::parent_location(&current);
                if !holding.insert(current) {
                    break;
                }
            }
        }
        let at_or_below = |location: &Location| {
            std::iter::successors(Some(location.clone()), crate::parent_location)
                .any(|at| replaced.contains(&at))
        };
        let lost = |step: &Step| match step {
            Step::Moved { to, .. } => at_or_below(to),
            Step::Created { location, .. } => at_or_below(location) || holding.contains(location),
            Step::Trashed { .. } => false,
        };
        let mut changed = false;
        self.entries.retain_mut(|entry| {
            let before = entry.steps.len();
            if entry.action == Action::MultiRename {
                let concerned = entry.steps.iter().any(lost);
                changed |= concerned;
                return !concerned;
            }
            entry.steps.retain(|step| !lost(step));
            let dropped = entry.steps.len() != before;
            changed |= dropped;
            entry.lost |= dropped;
            !(dropped && entry.steps.is_empty())
        });
        changed
    }

    /// The reason there is nothing to undo; `None` when there is.
    #[must_use]
    pub fn denial(&self) -> Option<Denial> {
        self.last().is_none().then(|| {
            Denial::new(
                DenialCode::NothingToUndo,
                gettext(
                    "Nothing to undo. Only moves, renames, moves to the trash, copies and new files, folders and links can be undone",
                ),
            )
        })
    }

    /// The operation that reverses the newest entry, with its report.
    #[must_use]
    pub fn undo_last(&self) -> Option<(u64, Undo, UndoReport)> {
        let entry = self.last().filter(|entry| !entry.steps.is_empty())?;
        let (undo, report) = Undo::new(entry.steps.clone());
        Some((entry.id, undo, report))
    }

    /// Applies the result of an undo of entry `id`: finished and dropped steps
    /// and those that failed for the second time leave the journal; steps not
    /// reached, left for later or failed for the first time stay. An entry
    /// without steps goes.
    pub fn settle(&mut self, id: u64, report: &UndoReport) {
        let Some(position) = self.entries.iter().position(|entry| entry.id == id) else {
            return;
        };
        let entry = &mut self.entries[position];
        let states = report.states();
        // The entry may have lost steps while the undo ran, none came and none
        // changed its place.
        let mut known = report.steps().iter().zip(&states);
        entry.steps.retain(|step| {
            let state = known.find(|(started, _)| *started == step);
            match state {
                Some((_, StepState::Pending | StepState::Kept)) | None => true,
                Some((_, StepState::Failed)) => {
                    let first = !entry.failed.contains(step);
                    if first {
                        entry.failed.push(step.clone());
                    } else {
                        entry.lost = true;
                    }
                    first
                }
                Some((_, StepState::Dropped)) => {
                    entry.lost = true;
                    false
                }
                Some((_, StepState::Done)) => false,
            }
        });
        if entry.steps.is_empty() {
            self.finish(position);
        }
    }
}

/// The result of reversing one step.
enum Reversed {
    Done,
    Dropped(JobError),
    Kept(Location),
    /// It failed and may work another time: said, and the step stays once.
    Failed(JobError),
    Cancelled,
}

fn display_name(location: &Location) -> String {
    crate::ops::source_name(location)
        .to_string_lossy()
        .into_owned()
}

fn job_error(location: &Location, message: impl Into<FailureText>) -> JobError {
    JobError {
        location: location.clone(),
        message: message.into(),
    }
}

fn dropped(location: &Location, message: impl Into<FailureText>) -> Reversed {
    Reversed::Dropped(job_error(location, message))
}

fn failed(location: &Location, message: impl Into<FailureText>) -> Reversed {
    Reversed::Failed(job_error(location, message))
}

/// Reverses the steps of one journal entry, newest first. Per-step errors are
/// reported; see [`Journal::settle`] for what stays in the journal.
pub struct Undo {
    steps: Arc<[Step]>,
    report: UndoReport,
    comment_sync: Option<crate::comments::CommentSync>,
}

impl Undo {
    #[must_use]
    pub fn new(steps: Vec<Step>) -> (Self, UndoReport) {
        let steps: Arc<[Step]> = steps.into();
        let report = UndoReport {
            steps: steps.clone(),
            states: Arc::new(Mutex::new(vec![StepState::Pending; steps.len()])),
        };
        (
            Self {
                steps,
                report: report.clone(),
                comment_sync: None,
            },
            report,
        )
    }

    /// Runs `operation` for the step at `at` and maps its outcome.
    fn nested(ctx: &mut JobCtx, operation: &mut dyn Operation, at: &Location) -> Reversed {
        if let Err(error) = operation.plan(ctx) {
            return match error {
                VfsError::Cancelled => Reversed::Cancelled,
                // Trying again would not change these.
                VfsError::Denied(_) | VfsError::Unsupported => dropped(at, FailureText::of(&error)),
                _ if error.is_not_found() => dropped(at, FailureText::of(&error)),
                _ => failed(at, FailureText::of(&error)),
            };
        }
        match operation.run(ctx) {
            Outcome::Ok | Outcome::NoMatches => Reversed::Done,
            Outcome::Cancelled => Reversed::Cancelled,
            Outcome::Failed(message) => failed(at, message),
            Outcome::Partial {
                errors, skipped, ..
            } => match errors.into_iter().next() {
                Some(error) => Reversed::Failed(error),
                None => Reversed::Kept(skipped.into_iter().next().unwrap_or_else(|| at.clone())),
            },
        }
    }

    /// Whether the folder `location` is in still exists; otherwise how its step
    /// ends.
    fn folder_exists(ctx: &JobCtx, location: &Location) -> Result<(), Reversed> {
        let Some(parent) = crate::parent_location(location) else {
            return Ok(());
        };
        match ctx.registry.resolve(&parent).stat(&parent) {
            Ok(entry) if entry.is_dir() || matches!(entry.kind, EntryKind::Symlink { .. }) => {
                Ok(())
            }
            Err(error) if !error.is_not_found() => Err(failed(location, FailureText::of(&error))),
            _ => Err(dropped(
                location,
                // Translators: {folder} is a folder path.
                gettext("The folder {folder} no longer exists")
                    .fill(&[("folder", &parent.to_string())]),
            )),
        }
    }

    fn reverse(
        ctx: &mut JobCtx,
        step: &Step,
        trash: &dyn Fn() -> Arc<dyn Vfs>,
        comments: Option<crate::comments::CommentSync>,
        remembered: &mut Remembered,
    ) -> Reversed {
        match step {
            Step::Moved { from, to, stamp } => {
                let name = display_name(to);
                match ctx.registry.resolve(to).stat(to) {
                    Ok(entry) if Stamp::of(&entry) == *stamp => {}
                    Ok(_) => {
                        return dropped(
                            to,
                            // Translators: {name} is a file or folder name.
                            gettext("“{name}” has changed since it was moved")
                                .fill(&[("name", &name)]),
                        );
                    }
                    Err(missing) if missing.is_not_found() => {
                        return dropped(
                            to,
                            // Translators: {name} is a file or folder name.
                            gettext("“{name}” is no longer where it was moved to")
                                .fill(&[("name", &name)]),
                        );
                    }
                    Err(error) => return failed(to, FailureText::of(&error)),
                }
                if let Err(reversed) = Self::folder_exists(ctx, from) {
                    return reversed;
                }
                let mut operation = crate::ops::Move::new(vec![to.clone()], from.clone());
                operation.options.copy_options.exact_destination = true;
                // Back on another file system it is copied: nothing of it may
                // become more open than it was.
                operation.options.copy_options.preserve_permissions = true;
                // The comment goes back with the file.
                if let Some(sync) = comments {
                    operation.set_comment_sync(sync);
                }
                operation.remembered = std::mem::take(remembered);
                let reversed = Self::nested(ctx, &mut operation, to);
                *remembered = operation.remembered;
                reversed
            }
            Step::Trashed { original, item } => {
                let trash = trash();
                if let Err(error) = trash.stat(item) {
                    return if error.is_not_found() {
                        dropped(
                            original,
                            // Translators: {name} is a file or folder name.
                            gettext("“{name}” is no longer in the trash")
                                .fill(&[("name", &display_name(original))]),
                        )
                    } else {
                        failed(original, FailureText::of(&error))
                    };
                }
                if let Err(reversed) = Self::folder_exists(ctx, original) {
                    return reversed;
                }
                let mut operation = crate::ops::Restore::new(vec![item.clone()]);
                operation.trash = Some(trash);
                operation.remembered = std::mem::take(remembered);
                let reversed = Self::nested(ctx, &mut operation, original);
                *remembered = operation.remembered;
                reversed
            }
            Step::Created { location, tree } => Self::trash_one(ctx, location, tree),
        }
    }

    fn trash_one(ctx: &JobCtx, location: &Location, tree: &Tree) -> Reversed {
        if let Err(reversed) = Self::still_as_created(ctx, location, tree) {
            return reversed;
        }
        let _released = crate::platform::folder_watch::release_locations([location]);
        match ctx.platform.trash(std::slice::from_ref(location)) {
            Ok(()) => Reversed::Done,
            Err(error) => failed(location, FailureText::of(&error)),
        }
    }

    /// Whether what was created at `location` is still what `tree` describes;
    /// otherwise how its step ends.
    fn still_as_created(ctx: &JobCtx, location: &Location, tree: &Tree) -> Result<(), Reversed> {
        let name = display_name(location);
        let vfs = ctx.registry.resolve(location);
        match Tree::read(vfs.as_ref(), location, &ctx.cancel) {
            Ok(Some(current)) if current == *tree => Ok(()),
            Ok(_) => Err(dropped(
                location,
                // Translators: {name} is a file or folder name.
                gettext("“{name}” was changed after it was created").fill(&[("name", &name)]),
            )),
            Err(VfsError::Cancelled) => Err(Reversed::Cancelled),
            Err(missing) if missing.is_not_found() => Err(dropped(
                location,
                // Translators: {name} is a file or folder name.
                gettext("“{name}” is no longer there").fill(&[("name", &name)]),
            )),
            Err(error) => Err(failed(location, FailureText::of(&error))),
        }
    }

    /// Moves the created items of the steps before `end` to the trash, newest
    /// first, in one call: as many as Delete gives it at once, and fewer when
    /// another kind of step comes or the next item holds one of the part (its
    /// tree is compared once that one is gone) or is one. Each is checked just
    /// before and has its own state. Returns the index of the first step it dealt
    /// with; `None` when the job was cancelled.
    fn trash_created(&self, ctx: &JobCtx, end: usize, errors: &mut Vec<JobError>) -> Option<usize> {
        let done = ctx.progress().files_done;
        let mut finished = 0u64;
        let mut finish = |ctx: &JobCtx, index: usize, reversed: Reversed| {
            match reversed {
                Reversed::Dropped(error) => {
                    self.report.set(index, StepState::Dropped);
                    errors.push(error);
                }
                Reversed::Failed(error) => {
                    self.report.set(index, StepState::Failed);
                    errors.push(error);
                }
                _ => self.report.set(index, StepState::Done),
            }
            finished += 1;
            ctx.items_done(done.saturating_add(finished));
        };
        let mut start = end;
        let mut part: Vec<(usize, &Location, &Tree)> = Vec::new();
        let mut taken: HashSet<&Path> = HashSet::new();
        // How much is read between the first check and the trash is limited too.
        let mut entries = 0;
        while start > 0 && part.len() < crate::ops::TRASH_AT_ONCE && entries < TREE_LIMIT {
            let index = start - 1;
            let Step::Created { location, tree } = &self.steps[index] else {
                break;
            };
            if part_of(location, tree, &taken) {
                break;
            }
            if ctx.cancel.is_cancelled() {
                return None;
            }
            start = index;
            entries += tree.below.len() + 1;
            match Self::still_as_created(ctx, location, tree) {
                Ok(()) => {
                    part.push((index, location, tree));
                    if let Location::Local(path) = location {
                        taken.insert(path);
                    }
                }
                Err(Reversed::Cancelled) => return None,
                Err(reversed) => finish(ctx, index, reversed),
            }
        }
        if ctx.cancel.is_cancelled() {
            return None;
        }
        let locations: Vec<Location> = part.iter().map(|(_, at, _)| (*at).clone()).collect();
        let result = if locations.is_empty() {
            Ok(())
        } else {
            ctx.platform.trash(&locations)
        };
        match result {
            Ok(()) => {
                for (index, ..) in part {
                    finish(ctx, index, Reversed::Done);
                }
            }
            Err(error) if part.len() == 1 => {
                let (index, location, _) = part[0];
                finish(ctx, index, failed(location, FailureText::of(&error)));
            }
            // The error is of one of them: some may be in the trash, and the
            // others may still go there. Each gets its own answer.
            Err(_) => {
                part.retain(|(index, location, _)| {
                    let left = !ctx
                        .registry
                        .resolve(location)
                        .stat(location)
                        .is_err_and(|error| error.is_not_found());
                    if !left {
                        finish(ctx, *index, Reversed::Done);
                    }
                    left
                });
                for (index, location, tree) in part {
                    ctx.wait_if_paused();
                    if ctx.cancel.is_cancelled() {
                        return None;
                    }
                    match Self::trash_one(ctx, location, tree) {
                        Reversed::Cancelled => return None,
                        reversed => finish(ctx, index, reversed),
                    }
                }
            }
        }
        ctx.publish_progress();
        Some(start)
    }
}

/// Whether the item created at `location` is one of `taken`, inside one or,
/// being a folder, holds one.
fn part_of(location: &Location, tree: &Tree, taken: &HashSet<&Path>) -> bool {
    let Location::Local(path) = location else {
        return false;
    };
    path.ancestors().any(|folder| taken.contains(folder))
        || (tree.root.kind == StampKind::Dir && taken.iter().any(|other| other.starts_with(path)))
}

impl Operation for Undo {
    fn kind(&self) -> JobKind {
        JobKind::Undo
    }

    fn set_comment_sync(&mut self, sync: crate::comments::CommentSync) {
        self.comment_sync = Some(sync);
    }

    fn locations(&self) -> Option<Vec<Location>> {
        // The folder of many items is reserved once.
        let mut seen = HashSet::new();
        Some(
            self.steps
                .iter()
                .flat_map(Step::locations)
                .filter(|location| seen.insert(location.clone()))
                .collect(),
        )
    }

    fn route(&self) -> Option<Route> {
        // The steps run newest first.
        let (source, destination) = self.steps.last()?.route();
        Some(Route {
            source,
            items: self.steps.len() as u64,
            destination: Some(destination),
        })
    }

    fn plan(&mut self, _ctx: &JobCtx) -> Result<Plan, VfsError> {
        Ok(Plan {
            files: self.steps.len() as u64,
            bytes: 0,
        })
    }

    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let mut errors = Vec::new();
        let mut skipped = Vec::new();
        // One view of the trash for all steps, made when the first needs it.
        let view = std::cell::OnceCell::new();
        let registry = ctx.registry.clone();
        let trash = || {
            view.get_or_init(|| crate::ops::job_trash(&registry))
                .clone()
        };
        // "Apply to all" holds for all steps.
        let mut remembered = Remembered::default();
        let mut next = self.steps.len();
        while next > 0 {
            ctx.wait_if_paused();
            if ctx.cancel.is_cancelled() {
                return Outcome::Cancelled;
            }
            let index = next - 1;
            let step = self.steps[index].clone();
            let mut progress = ctx.progress();
            let done = progress.files_done;
            let (source, destination) = step.route();
            progress.current = Some(if trash::is_trash(&source) {
                destination
            } else {
                source
            });
            ctx.set_progress(progress);
            if matches!(step, Step::Created { .. }) {
                let Some(start) = self.trash_created(ctx, next, &mut errors) else {
                    return Outcome::Cancelled;
                };
                next = start;
                continue;
            }
            next = index;
            // One step is one item, whatever the operation that does it counts.
            ctx.limit_items(Some(done.saturating_add(1)));
            let reversed = Self::reverse(ctx, &step, &trash, self.comment_sync, &mut remembered);
            ctx.limit_items(None);
            match reversed {
                Reversed::Done => self.report.set(index, StepState::Done),
                Reversed::Dropped(error) => {
                    self.report.set(index, StepState::Dropped);
                    errors.push(error);
                }
                Reversed::Failed(error) => {
                    self.report.set(index, StepState::Failed);
                    errors.push(error);
                }
                Reversed::Kept(location) => {
                    self.report.set(index, StepState::Kept);
                    skipped.push(location);
                }
                Reversed::Cancelled => return Outcome::Cancelled,
            }
            let mut progress = ctx.progress();
            progress.files_done = done.saturating_add(1);
            ctx.set_progress(progress);
        }
        Outcome::from_results(errors, skipped)
    }
}

#[cfg(test)]
mod tests;
