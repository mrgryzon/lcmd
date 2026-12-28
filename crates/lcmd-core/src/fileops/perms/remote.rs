//! The attribute job on a backend with
//! [`VfsCaps::CHANGE_ATTRIBUTES`](crate::VfsCaps::CHANGE_ATTRIBUTES) (the
//! built-in SFTP client): the same walk as on native paths, through the
//! [`Vfs`]. Only permissions and modification times can change there.
//!
//! Symbolic links are never followed: each entry is examined right before it is
//! changed or entered ([`Vfs::stat`] describes a link itself), and changes go
//! through [`Vfs::set_entry_attributes`], which does not follow one either. A
//! server has no directory handles to walk by, so a folder that someone else
//! swaps for a link between that look and the listing is not noticed.

use std::io;

use crate::i18n::{Fill, gettext};
use crate::jobs::{JobError, PauseControl};
use crate::{CancelToken, Entry, EntryKind, Location, Vfs, VfsError, VfsRegistry};

use super::apply::{NodeKind, Step, after_contents, message, new_mode};
use super::change::{MAX_DEPTH, NativeChange, PermissionChange, Recursion};
use super::mode;

/// Whether `error` means the server cannot be reached any more: every further
/// entry would fail the same way, each after a connection attempt.
fn disconnected(error: &VfsError) -> bool {
    matches!(error, VfsError::Io { source, .. } if matches!(
        source.kind(),
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::NotConnected
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::TimedOut
            // A refused login; a refused operation is `PermissionDenied` itself.
            | io::ErrorKind::PermissionDenied
    ))
}

/// How many entries [`apply`] will visit (for progress), without following
/// links. Folders that cannot be listed count as one.
///
/// # Errors
///
/// [`VfsError::Cancelled`], or the error of a server that cannot be reached.
pub(super) fn count(
    registry: &VfsRegistry,
    targets: &[Location],
    recursion: Recursion,
    cancel: &CancelToken,
) -> Result<u64, VfsError> {
    let mut total = 0;
    for target in targets {
        total += 1;
        if recursion == Recursion::None {
            continue;
        }
        let vfs = registry.resolve(target);
        let mut pending = match vfs.stat_with_cancel(target, cancel) {
            Ok(entry) if entry.kind == EntryKind::Dir => vec![(target.clone(), 0)],
            Err(error) if disconnected(&error) => return Err(error),
            _ => Vec::new(),
        };
        while let Some((folder, depth)) = pending.pop() {
            let listed = vfs.read_dir(&folder, cancel, &mut |batch| {
                for entry in batch {
                    total += 1;
                    if depth < MAX_DEPTH && entry.kind == EntryKind::Dir {
                        pending.push((entry.location, depth + 1));
                    }
                }
            });
            match listed {
                Err(VfsError::Cancelled) => return Err(VfsError::Cancelled),
                Err(error) if disconnected(&error) => return Err(error),
                _ => {}
            }
        }
    }
    if cancel.is_cancelled() {
        return Err(VfsError::Cancelled);
    }
    Ok(total)
}

/// Applies `change` to `targets` and returns what failed. It stops at the first
/// sign that the server is gone.
pub(super) fn apply(
    registry: &VfsRegistry,
    targets: &[Location],
    change: &NativeChange<'_>,
    cancel: &CancelToken,
    pause: &PauseControl,
    progress: &mut dyn FnMut(&Location),
) -> Vec<JobError> {
    let mut errors = Vec::new();
    for target in targets {
        let vfs = registry.resolve(target);
        let mut walk = Walk {
            vfs: &*vfs,
            change,
            cancel,
            pause,
            progress: &mut *progress,
            errors: &mut errors,
            lost: false,
        };
        walk.visit(target, true, 0);
        if walk.lost || cancel.is_cancelled() {
            break;
        }
    }
    errors
}

struct Walk<'a> {
    vfs: &'a dyn Vfs,
    change: &'a NativeChange<'a>,
    cancel: &'a CancelToken,
    pause: &'a PauseControl,
    progress: &'a mut dyn FnMut(&Location),
    errors: &'a mut Vec<JobError>,
    /// The server is gone: nothing more is tried.
    lost: bool,
}

fn kind_of(entry: &Entry) -> NodeKind {
    match entry.kind {
        EntryKind::Dir => NodeKind::Dir,
        EntryKind::Symlink { .. } => NodeKind::Symlink,
        EntryKind::File | EntryKind::Special => NodeKind::File,
    }
}

impl Walk<'_> {
    fn stopped(&self) -> bool {
        self.lost || self.cancel.is_cancelled()
    }

    fn report(&mut self, location: &Location, message: String) {
        self.errors.push(JobError {
            location: location.clone(),
            message: message.into(),
        });
    }

    fn fail(&mut self, location: &Location, step: Step, error: VfsError) {
        if matches!(error, VfsError::Cancelled) {
            return;
        }
        self.lost |= disconnected(&error);
        let text = match error {
            VfsError::PermissionDenied(_) => {
                message(step, &io::Error::from(io::ErrorKind::PermissionDenied))
            }
            VfsError::Unsupported if step == Step::Mode => {
                gettext("The server does not support changing permissions")
            }
            VfsError::Unsupported if step == Step::Times => {
                gettext("The server cannot change this modification time")
            }
            // Not the kind: a refused login must not read as refused permissions.
            VfsError::Io { source, .. } => message(step, &io::Error::other(source.to_string())),
            other => message(step, &io::Error::other(other.to_string())),
        };
        self.report(location, text);
    }

    fn inspect(&mut self, location: &Location) -> Option<Entry> {
        match self.vfs.stat_with_cancel(location, self.cancel) {
            Ok(entry) => Some(entry),
            Err(error) => {
                self.fail(location, Step::Inspect, error);
                None
            }
        }
    }

    /// The change for an entry of `kind`, as [`super::apply`] picks it.
    fn change_for(&self, kind: NodeKind, top: bool) -> Option<PermissionChange> {
        let change = match kind {
            NodeKind::Dir => self.change.folders,
            NodeKind::File | NodeKind::Symlink => self.change.files,
        };
        let applies = top
            || match self.change.recursion {
                Recursion::None => false,
                Recursion::All => true,
                Recursion::FilesOnly => kind != NodeKind::Dir,
                Recursion::FoldersOnly => kind == NodeKind::Dir,
            };
        (applies && !change.is_empty()).then_some(*change)
    }

    fn visit(&mut self, location: &Location, top: bool, depth: usize) {
        self.pause.wait();
        if self.stopped() {
            return;
        }
        let Some(entry) = self.inspect(location) else {
            (self.progress)(location);
            return;
        };
        let kind = kind_of(&entry);
        let change = self.change_for(kind, top);
        let descends = kind == NodeKind::Dir && (!top || self.change.recursion != Recursion::None);
        if !descends {
            if let Some(change) = change {
                self.apply_one(&entry, &change);
            }
            (self.progress)(location);
            return;
        }
        let later = change.filter(|change| {
            entry
                .attrs
                .unix_mode
                .is_some_and(|current| after_contents(change, current))
        });
        if let Some(change) = change.filter(|_| later.is_none()) {
            self.apply_one(&entry, &change);
        }
        if !self.stopped() {
            self.contents(location, depth);
        }
        if let Some(change) = later
            && !self.stopped()
            && let Some(current) = self.inspect(location)
        {
            if current.kind == EntryKind::Dir {
                self.apply_one(&current, &change);
            } else {
                let error =
                    io::Error::other(gettext("the folder was replaced while it was changed"));
                self.report(location, message(Step::Inspect, &error));
            }
        }
        (self.progress)(location);
    }

    fn contents(&mut self, folder: &Location, depth: usize) {
        if depth >= MAX_DEPTH {
            let error = io::Error::other(gettext("too deep"));
            self.report(folder, message(Step::TooDeep, &error));
            return;
        }
        let mut children = Vec::new();
        let listed = self.vfs.read_dir(folder, self.cancel, &mut |batch| {
            children.extend(batch.into_iter().map(|entry| entry.location));
        });
        if let Err(error) = listed {
            self.fail(folder, Step::List, error);
            return;
        }
        for child in children {
            if self.stopped() {
                break;
            }
            self.visit(&child, false, depth + 1);
        }
    }

    fn apply_one(&mut self, entry: &Entry, change: &PermissionChange) {
        let location = &entry.location;
        let kind = kind_of(entry);
        // The policy refuses these before the job runs.
        if change.owner.is_some() {
            self.fail(location, Step::Owner, VfsError::Unsupported);
        }
        if change.group.is_some() {
            self.fail(location, Step::Group, VfsError::Unsupported);
        }
        if change.accessed.is_some() || !change.attributes.is_empty() {
            self.fail(location, Step::Attributes, VfsError::Unsupported);
        }
        let current = entry.attrs.unix_mode;
        if current.is_none() && kind != NodeKind::Symlink && !change.mode.is_empty() {
            self.report(
                location,
                gettext("The server does not report the permissions of this item"),
            );
        }
        let wanted = current.and_then(|current| new_mode(change, kind, current));
        if let Some(wanted) = wanted {
            match self.vfs.set_entry_attributes(location, Some(wanted), None) {
                Ok(()) => self.verify_mode(location, wanted),
                Err(error) => self.fail(location, Step::Mode, error),
            }
        }
        if let Some(modified) = change.modified
            && !self.lost
            && let Err(error) = self
                .vfs
                .set_entry_attributes(location, None, Some(modified))
        {
            self.fail(location, Step::Times, error);
        }
    }

    /// A server may accept a change and leave bits out (OpenSSH drops the set
    /// group ID bit for a group the user is not in; a Windows server keeps
    /// hardly any).
    fn verify_mode(&mut self, location: &Location, wanted: u32) {
        let Some(entry) = self.inspect(location) else {
            return;
        };
        if let Some(found) = entry.attrs.unix_mode
            && found & mode::PERMISSION_BITS != wanted
        {
            // Translators: {mode} is a file's permissions such as "rwxr-xr-x".
            let text = gettext("The server did not set all permissions; they are now {mode}")
                .fill(&[("mode", &mode::to_symbolic(found & mode::PERMISSION_BITS))]);
            self.report(location, text);
        }
    }
}
