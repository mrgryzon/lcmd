//! Path-based application (Windows, other Unix systems; tested on Linux as well):
//! `symlink_metadata` decides, links are never followed.

use std::fs::{self, Metadata};
use std::io;
use std::path::Path;

use super::{NodeKind, Step, Walker, after_contents};
use crate::perms::change::{MAX_DEPTH, PermissionChange};

/// Applies the walker's changes to `root` and, as it says, to its contents.
#[cfg_attr(all(test, target_os = "linux"), allow(dead_code))]
pub(in crate::fileops::perms) fn apply_tree(walker: &mut Walker<'_>, root: &Path) {
    visit(walker, root, true, 0);
}

fn kind_of(metadata: &Metadata) -> NodeKind {
    let kind = metadata.file_type();
    if kind.is_symlink() {
        NodeKind::Symlink
    } else if kind.is_dir() {
        NodeKind::Dir
    } else {
        NodeKind::File
    }
}

#[cfg(unix)]
fn mode_of(metadata: &Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    metadata.mode()
}

#[cfg(not(unix))]
fn mode_of(_metadata: &Metadata) -> u32 {
    0
}

fn visit(walker: &mut Walker<'_>, path: &Path, top: bool, depth: usize) {
    if !walker.proceed() {
        return;
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => {
            walker.fail(path, Step::Inspect, error);
            walker.done(path);
            return;
        }
    };
    let kind = kind_of(&metadata);
    let change = walker.change_for(kind, top).copied();
    if kind != NodeKind::Dir || !walker.descends(top) {
        if let Some(change) = change {
            apply_one(walker, path, &metadata, kind, &change);
        }
        walker.done(path);
        return;
    }
    let later = change.filter(|change| after_contents(change, mode_of(&metadata)));
    if let Some(change) = change.filter(|_| later.is_none()) {
        apply_one(walker, path, &metadata, kind, &change);
    }
    if depth >= MAX_DEPTH {
        walker.fail(
            path,
            Step::TooDeep,
            io::Error::other(crate::i18n::gettext("too deep")),
        );
    } else {
        match fs::read_dir(path).and_then(Iterator::collect::<io::Result<Vec<_>>>) {
            Ok(entries) => {
                for entry in entries {
                    if walker.cancel.is_cancelled() {
                        break;
                    }
                    visit(walker, &entry.path(), false, depth + 1);
                }
            }
            Err(error) => walker.fail(path, Step::List, error),
        }
    }
    if let Some(change) = later {
        match fs::symlink_metadata(path) {
            Ok(current) if current.is_dir() => {
                apply_one(walker, path, &current, kind, &change);
            }
            Ok(_) => walker.fail(
                path,
                Step::Inspect,
                io::Error::other(crate::i18n::gettext(
                    "the folder was replaced while it was changed",
                )),
            ),
            Err(error) => walker.fail(path, Step::Inspect, error),
        }
    }
    walker.done(path);
}

fn apply_one(
    walker: &mut Walker<'_>,
    path: &Path,
    metadata: &Metadata,
    kind: NodeKind,
    change: &PermissionChange,
) {
    if let Err((step, error)) = apply_unix(path, metadata, kind, change)
        .and_then(|()| apply_windows(path, metadata, change))
        .and_then(|()| apply_times(path, metadata, change))
    {
        walker.fail(path, step, error);
    }
}

#[cfg(unix)]
fn apply_unix(
    path: &Path,
    metadata: &Metadata,
    kind: NodeKind,
    change: &PermissionChange,
) -> Result<(), (Step, io::Error)> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    use super::new_mode;
    let owner = change.owner.filter(|&owner| owner != metadata.uid());
    let group = change.group.filter(|&group| group != metadata.gid());
    let mut mode = metadata.mode();
    if owner.is_some() || group.is_some() {
        let step = if owner.is_some() {
            Step::Owner
        } else {
            Step::Group
        };
        std::os::unix::fs::lchown(path, owner, group).map_err(|error| (step, error))?;
        if kind != NodeKind::Symlink {
            mode = fs::symlink_metadata(path)
                .map_err(|error| (Step::Inspect, error))?
                .mode();
        }
    }
    if let Some(wanted) = new_mode(change, kind, mode) {
        // Checked right before: `set_permissions` follows links.
        let current = fs::symlink_metadata(path).map_err(|error| (Step::Inspect, error))?;
        if !current.file_type().is_symlink() {
            fs::set_permissions(path, fs::Permissions::from_mode(wanted))
                .map_err(|error| (Step::Mode, error))?;
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn apply_unix(
    _path: &Path,
    _metadata: &Metadata,
    _kind: NodeKind,
    change: &PermissionChange,
) -> Result<(), (Step, io::Error)> {
    if !change.mode.is_empty() {
        return Err((Step::Mode, io::Error::from(io::ErrorKind::Unsupported)));
    }
    if change.owner.is_some() {
        return Err((Step::Owner, io::Error::from(io::ErrorKind::Unsupported)));
    }
    if change.group.is_some() {
        return Err((Step::Group, io::Error::from(io::ErrorKind::Unsupported)));
    }
    Ok(())
}

#[cfg(windows)]
fn apply_windows(
    path: &Path,
    metadata: &Metadata,
    change: &PermissionChange,
) -> Result<(), (Step, io::Error)> {
    use std::os::windows::fs::MetadataExt;

    use crate::perms::win::SETTABLE;
    if change.attributes.is_empty() {
        return Ok(());
    }
    let current = metadata.file_attributes() & SETTABLE;
    let wanted = change.attributes.apply(current) & SETTABLE;
    if wanted == current {
        return Ok(());
    }
    crate::platform::set_windows_attributes(path, wanted).map_err(|error| (Step::Attributes, error))
}

#[cfg(not(windows))]
fn apply_windows(
    _path: &Path,
    _metadata: &Metadata,
    change: &PermissionChange,
) -> Result<(), (Step, io::Error)> {
    if change.attributes.is_empty() {
        Ok(())
    } else {
        Err((
            Step::Attributes,
            io::Error::from(io::ErrorKind::Unsupported),
        ))
    }
}

/// Through `filetime` (`utimensat` with `AT_SYMLINK_NOFOLLOW` on Unix, a reparse-point
/// handle on Windows): `std::fs::set_times_nofollow` needs a newer Rust than the
/// minimum (1.95).
#[allow(deprecated)]
fn apply_times(
    path: &Path,
    metadata: &Metadata,
    change: &PermissionChange,
) -> Result<(), (Step, io::Error)> {
    use filetime::FileTime;
    if change.modified.is_none() && change.accessed.is_none() {
        return Ok(());
    }
    let accessed = match change.accessed {
        Some(time) => time,
        None => metadata
            .accessed()
            .map_err(|error| (Step::Inspect, error))?,
    };
    let modified = match change.modified {
        Some(time) => time,
        None => metadata
            .modified()
            .map_err(|error| (Step::Inspect, error))?,
    };
    filetime::set_symlink_file_times(
        path,
        FileTime::from_system_time(accessed),
        FileTime::from_system_time(modified),
    )
    .map_err(|error| (Step::Times, error))
}
