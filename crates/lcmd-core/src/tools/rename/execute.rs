//! Carrying out a batch of renames, so that it can be stopped anywhere and undone.
//!
//! A batch is cut into groups that depend on nothing but the groups before them:
//! an item whose new name is still the old name of another one comes after it.
//! Such a group is one item, renamed in one step, or a cycle (a swap, a change of
//! case only): its items all go to temporary names in their folders first.
//! Between two groups every item has its old or its new name, so a cancelled batch
//! stops there; a cycle under way is taken back first. An error takes back
//! everything done so far, newest first.
//!
//! Whatever happens, [`Batch::at`] tells where each item is, so what could not be
//! taken back can still be undone.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::{RenameError, RenameRollbackFailure, paths};
use crate::Location;
use crate::i18n::{Fill, gettext};
use crate::unfinished::Unfinished;

/// One rename of a batch: `from` and `to` are both below `base`.
pub(super) struct Change {
    pub from: PathBuf,
    pub to: PathBuf,
    pub base: PathBuf,
}

impl Change {
    /// A change whose base is the folder of `anchor`.
    pub fn new(from: PathBuf, to: PathBuf, anchor: &Path) -> Result<Self, RenameError> {
        let base = anchor
            .parent()
            .filter(|base| !base.as_os_str().is_empty())
            .ok_or_else(|| {
                RenameError::Invalid(format!("{} has no parent folder", anchor.display()))
            })?
            .to_path_buf();
        Ok(Self { from, to, base })
    }
}

/// Who follows a batch and may stop it.
pub(super) trait Watch {
    /// Whether to stop now, between two groups; may wait (a paused job).
    fn stop(&self) -> bool;
    /// Whether to give up the cycle under way.
    fn cancelled(&self) -> bool;
    /// `path` is being renamed; `done` items have their new name.
    fn renaming(&self, path: &Path, done: usize);
}

/// Nobody: the batch runs to its end.
pub(super) struct Unwatched;

impl Watch for Unwatched {
    fn stop(&self) -> bool {
        false
    }
    fn cancelled(&self) -> bool {
        false
    }
    fn renaming(&self, _path: &Path, _done: usize) {}
}

/// How a batch ended.
#[derive(Debug)]
pub(super) enum End {
    Complete,
    /// Stopped on request: what was renamed stays renamed.
    Cancelled,
    /// Everything was taken back, except what the error names.
    Failed(RenameError),
}

/// What a batch did.
#[derive(Debug)]
pub(super) struct Batch {
    /// Where each item is now, in the order of the changes.
    pub at: Vec<PathBuf>,
    /// The folders that were created and are still there, outermost first.
    pub created: Vec<PathBuf>,
    pub end: End,
}

/// Carries out `changes`; `rename` renames one path.
pub(super) fn execute(
    fs: paths::RenameFs<'_>,
    changes: &[Change],
    rename: &mut dyn FnMut(&Path, &Path) -> std::io::Result<()>,
    watch: &dyn Watch,
) -> Batch {
    let mut run = Run {
        fs,
        changes,
        rename,
        watch,
        at: changes.iter().map(|change| change.from.clone()).collect(),
        created: Vec::new(),
        moves: Vec::new(),
        done: 0,
        aside: Unfinished::default(),
    };
    let end = run.run();
    Batch {
        at: run.at,
        created: run.created,
        end,
    }
}

/// Why a group was not finished.
enum Stop {
    Cancelled,
    Failed(RenameError),
}

impl From<RenameError> for Stop {
    fn from(error: RenameError) -> Self {
        Self::Failed(error)
    }
}

/// A rename that was done.
struct Moved {
    group: usize,
    index: usize,
    from: PathBuf,
    to: PathBuf,
}

/// What taking back left undone.
struct TakenBack {
    failures: Vec<RenameRollbackFailure>,
    /// It was cancelled before the first group.
    stopped: bool,
}

struct Run<'a> {
    fs: paths::RenameFs<'a>,
    changes: &'a [Change],
    rename: &'a mut dyn FnMut(&Path, &Path) -> std::io::Result<()>,
    watch: &'a dyn Watch,
    at: Vec<PathBuf>,
    created: Vec<PathBuf>,
    moves: Vec<Moved>,
    /// How many items have their new name.
    done: usize,
    /// Stands for the items of a cycle while they have temporary names.
    aside: Unfinished,
}

impl Run<'_> {
    fn run(&mut self) -> End {
        match self.check() {
            Ok(()) => {}
            Err(Stop::Cancelled) => return End::Cancelled,
            Err(Stop::Failed(error)) => return End::Failed(error),
        }
        for (number, group) in groups(self.changes).iter().enumerate() {
            if self.watch.stop() {
                return End::Cancelled;
            }
            let created = self.created.len();
            match self.group(number, group) {
                Ok(()) => {}
                Err(Stop::Cancelled) => {
                    let back = self.take_back(number);
                    if back.failures.is_empty() {
                        // The folders of the groups before are in use.
                        self.remove_created(created);
                        return End::Cancelled;
                    }
                    return End::Failed(self.failed(RenameError::Cancelled, back, created));
                }
                Err(Stop::Failed(error)) => {
                    let back = self.take_back(0);
                    return End::Failed(self.failed(error, back, 0));
                }
            }
        }
        End::Complete
    }

    /// What can be told before anything is changed.
    fn check(&self) -> Result<(), Stop> {
        let stop = || {
            if self.watch.stop() {
                Err(Stop::Cancelled)
            } else {
                Ok(())
            }
        };
        for change in self.changes {
            stop()?;
            let missing = paths::verify_chain(self.fs, &change.base, &change.from)?;
            if let Some(missing) = missing.first() {
                // Translators: {path} is a file system path.
                return Err(Stop::Failed(RenameError::Invalid(
                    gettext("{path} no longer exists").fill(&[("path", &missing.display())]),
                )));
            }
            paths::verify_chain(self.fs, &change.base, &change.to)?;
        }
        // Permissive about case here: a case-only rename on a case-insensitive file
        // system finds its own source. The check before each rename is exact.
        let sources = self
            .changes
            .iter()
            .map(|change| loose_key(&change.from))
            .collect::<HashSet<_>>();
        for change in self.changes {
            stop()?;
            if !sources.contains(&loose_key(&change.to)) && self.fs.exists(&change.to) {
                return Err(Stop::Failed(taken(&change.to)));
            }
        }
        Ok(())
    }

    fn group(&mut self, number: usize, group: &Group) -> Result<(), Stop> {
        if group.cycle {
            let temporary: Vec<PathBuf> = group
                .items
                .iter()
                .map(|&index| temporary_path(self.fs, &self.changes[index].from, index))
                .collect();
            // Until the group is done or taken back.
            self.aside = crate::unfinished::aside(
                group
                    .items
                    .iter()
                    .zip(&temporary)
                    .map(|(&index, temporary)| {
                        (
                            Location::local(&self.changes[index].from),
                            Location::local(temporary),
                        )
                    })
                    .collect::<Vec<_>>()
                    .iter()
                    .map(|(from, to)| (from, to)),
            );
            for (&index, temporary) in group.items.iter().zip(temporary) {
                if self.watch.cancelled() {
                    return Err(Stop::Cancelled);
                }
                self.watch.renaming(&self.changes[index].from, self.done);
                self.leave(number, index, temporary)?;
            }
        }
        for &index in &group.items {
            if group.cycle && self.watch.cancelled() {
                return Err(Stop::Cancelled);
            }
            self.arrive(number, index)?;
        }
        self.aside.strike();
        Ok(())
    }

    /// Renames the item from its old name to `to`, a free name.
    fn leave(&mut self, group: usize, index: usize, to: PathBuf) -> Result<(), RenameError> {
        let change = &self.changes[index];
        paths::verify_chain(self.fs, &change.base, &change.from)?;
        self.step(group, index, to, &change.from)
    }

    /// Gives the item its new name, creating the folders it needs.
    fn arrive(&mut self, group: usize, index: usize) -> Result<(), RenameError> {
        let changes = self.changes;
        let Change { from, to, base } = &changes[index];
        self.watch.renaming(from, self.done);
        paths::create_missing(self.fs, base, to, &mut self.created)?;
        if let Some(missing) = paths::verify_chain(self.fs, base, to)?.first() {
            // Translators: {path} is a file system path.
            return Err(RenameError::Invalid(
                gettext("{path} disappeared").fill(&[("path", &missing.display())]),
            ));
        }
        if self.fs.exists(to) {
            return Err(taken(to));
        }
        if self.at[index] == *from {
            self.leave(group, index, to.clone())?;
        } else {
            self.step(group, index, to.clone(), to)?;
        }
        self.done += 1;
        self.watch.renaming(from, self.done);
        Ok(())
    }

    /// `named` is the path an error is about.
    fn step(
        &mut self,
        group: usize,
        index: usize,
        to: PathBuf,
        named: &Path,
    ) -> Result<(), RenameError> {
        let from = self.at[index].clone();
        (self.rename)(&from, &to).map_err(|source| {
            // Another program was there first.
            if source.kind() == std::io::ErrorKind::AlreadyExists && to == self.changes[index].to {
                return taken(&to);
            }
            RenameError::Io {
                path: named.to_path_buf(),
                source,
            }
        })?;
        self.at[index].clone_from(&to);
        self.moves.push(Moved {
            group,
            index,
            from,
            to,
        });
        Ok(())
    }

    /// Takes back the renames of the groups from `first` on, newest first: the last
    /// group whole, the ones before it until the batch is cancelled.
    fn take_back(&mut self, first: usize) -> TakenBack {
        let mut back = TakenBack {
            failures: Vec::new(),
            stopped: false,
        };
        // An item that could not be moved stays where it is.
        let mut stranded = HashSet::new();
        let mut group = None;
        while let Some(last) = self.moves.pop_if(|last| last.group >= first) {
            if group.is_some_and(|group| group != last.group) && self.watch.stop() {
                back.stopped = true;
                self.moves.push(last);
                break;
            }
            group = Some(last.group);
            if stranded.contains(&last.index) {
                continue;
            }
            match self.reverse(&last) {
                Ok(()) => {
                    let change = &self.changes[last.index];
                    if last.to == change.to {
                        self.done = self.done.saturating_sub(1);
                    }
                    self.at[last.index] = last.from;
                    self.watch.renaming(&change.from, self.done);
                }
                Err(source) => {
                    stranded.insert(last.index);
                    back.failures.push(RenameRollbackFailure {
                        from: last.to,
                        to: last.from,
                        source,
                    });
                }
            }
        }
        back
    }

    fn reverse(&mut self, moved: &Moved) -> std::io::Result<()> {
        let base = &self.changes[moved.index].base;
        for path in [&moved.to, &moved.from] {
            paths::verify_chain(self.fs, base, path).map_err(|error| match error {
                RenameError::Io { source, .. } => source,
                other => std::io::Error::other(other.to_string()),
            })?;
        }
        if self.fs.exists(&moved.from) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                gettext("original path is occupied during rollback; staged file preserved"),
            ));
        }
        (self.rename)(&moved.to, &moved.from)
    }

    /// Removes the folders created after the first `kept` ones again, innermost
    /// first; one that is not empty stays (a stranded item keeps its folder).
    fn remove_created(&mut self, kept: usize) {
        let mut left = Vec::new();
        for folder in self.created.drain(kept..).rev() {
            if !paths::remove_created_dir(self.fs, &folder) {
                left.push(folder);
            }
        }
        self.created.extend(left.into_iter().rev());
    }

    fn failed(&mut self, primary: RenameError, back: TakenBack, created: usize) -> RenameError {
        self.remove_created(created);
        // After a cancelled rollback, folders are in use.
        let kept_dirs = if back.stopped {
            Vec::new()
        } else {
            self.created[created..].to_vec()
        };
        if back.failures.is_empty() && kept_dirs.is_empty() && !back.stopped {
            return primary;
        }
        RenameError::Rollback {
            primary: Box::new(primary),
            failures: back.failures,
            kept_dirs,
            still_renamed: if back.stopped { self.done } else { 0 },
        }
    }
}

fn taken(path: &Path) -> RenameError {
    // Translators: {path} is a file system path.
    RenameError::Invalid(
        gettext("destination already exists: {path}").fill(&[("path", &path.display())]),
    )
}

fn temporary_path(fs: paths::RenameFs<'_>, path: &Path, index: usize) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let mut counter = 0u64;
    loop {
        let candidate = parent.join(format!(
            ".lcmd-rename-{}-{index}-{counter}",
            std::process::id()
        ));
        if !fs.exists(&candidate) {
            return candidate;
        }
        counter = counter.wrapping_add(1);
    }
}

/// A case-folded path: two paths that may be one on the file system have the same.
fn loose_key(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_lowercase())
}

/// Items that can only be renamed together, in the order of the batch.
#[derive(Debug, PartialEq, Eq)]
struct Group {
    items: Vec<usize>,
    /// Each new name is the old name of an item of the group.
    cycle: bool,
}

/// The groups of `changes`, each after those that free its new names; otherwise in
/// the order of the batch. These are the strongly connected components of "needs
/// the name of", which Tarjan's algorithm finds in this very order.
fn groups(changes: &[Change]) -> Vec<Group> {
    const NEW: usize = usize::MAX;
    let mut sources: HashMap<PathBuf, Vec<usize>> = HashMap::new();
    for (index, change) in changes.iter().enumerate() {
        sources
            .entry(loose_key(&change.from))
            .or_default()
            .push(index);
    }
    let needs: Vec<&[usize]> = changes
        .iter()
        .map(|change| {
            sources
                .get(&loose_key(&change.to))
                .map_or(&[][..], Vec::as_slice)
        })
        .collect();
    let mut found = Vec::new();
    let mut number = vec![NEW; changes.len()];
    let mut low = vec![0; changes.len()];
    let mut open = vec![false; changes.len()];
    let mut stack = Vec::new();
    let mut next = 0;
    for root in 0..changes.len() {
        if number[root] != NEW {
            continue;
        }
        // (item, how many of its needs were looked at); no recursion: a chain can
        // be as long as the batch.
        let mut path = vec![(root, 0)];
        while let Some((item, seen)) = path.last_mut() {
            let item = *item;
            if *seen == 0 {
                number[item] = next;
                low[item] = next;
                next += 1;
                stack.push(item);
                open[item] = true;
            }
            if let Some(&needed) = needs[item].get(*seen) {
                *seen += 1;
                if number[needed] == NEW {
                    path.push((needed, 0));
                } else if open[needed] {
                    low[item] = low[item].min(number[needed]);
                }
                continue;
            }
            path.pop();
            if let Some((parent, _)) = path.last() {
                low[*parent] = low[*parent].min(low[item]);
            }
            if low[item] == number[item] {
                let start = stack
                    .iter()
                    .rposition(|other| *other == item)
                    .unwrap_or_default();
                let mut items = stack.split_off(start);
                for item in &items {
                    open[*item] = false;
                }
                items.sort_unstable();
                let cycle = items.len() > 1 || needs[item].contains(&item);
                found.push(Group { items, cycle });
            }
        }
    }
    found
}

#[cfg(test)]
#[path = "execute/tests.rs"]
mod tests;
