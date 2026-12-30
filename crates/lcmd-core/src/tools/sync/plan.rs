use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use super::case::{case_key, ignores_case};
use super::check::{Check, Known, Seen, Target};
use super::run::{EmptyFolder, Role, SyncStep};
use super::{DiffItem, DiffStatus, SyncAction, SyncOptions, SyncPlanError, same_kind};
use crate::i18n::{Fill, gettext};
use crate::jobs::DeleteMode;
use crate::ops::{Copy, CopyOptions, Delete, DeleteOptions, Mkdir, Rename};
use crate::policy::{Denial, DenialCode, FsOperation};
use crate::vfs::{Vfs, VfsRegistry};
use crate::{Entry, EntryKind, Location, Side, VfsError};

/// Whether the file systems of both roots allow the actions chosen in `items`, as
/// the operation policy decides: copying to a side is [`FsOperation::Copy`] into
/// it (sources: the other root), deleting on a side [`FsOperation::Delete`] there.
/// Lets the sync window refuse a run with the reason before submitting jobs (the
/// jobs check again). May block like [`VfsRegistry::info`]: call from a worker or
/// pass a registry whose infos are cached.
pub fn check_actions(
    registry: &VfsRegistry,
    items: &[DiffItem],
    left_root: &Location,
    right_root: &Location,
) -> Result<(), Denial> {
    let used = |action| items.iter().any(|item| item.action == action);
    let sides = [left_root.clone()];
    let other = [right_root.clone()];
    if used(SyncAction::CopyToRight) {
        registry.check(FsOperation::Copy, &sides, Some(right_root))?;
    }
    if used(SyncAction::CopyToLeft) {
        registry.check(FsOperation::Copy, &other, Some(left_root))?;
    }
    // Deletions happen inside the root, so the root's own info decides (not its
    // parent's, as for a selected entry).
    let delete_in = |root: &Location| {
        crate::policy::check(
            FsOperation::Delete,
            &crate::policy::OpContext::new().source(&registry.info(root)),
        )
    };
    if used(SyncAction::DeleteLeft) {
        delete_in(left_root)?;
    }
    if used(SyncAction::DeleteRight) {
        delete_in(right_root)?;
    }
    // A replace deletes the target entry before copying: the target side must
    // allow deleting too.
    let replaces = |action| {
        items
            .iter()
            .any(|item| item.action == action && item.is_replace())
    };
    if replaces(SyncAction::CopyToRight) {
        delete_in(right_root)?;
    }
    if replaces(SyncAction::CopyToLeft) {
        delete_in(left_root)?;
    }
    check_case(registry, items, left_root, right_root)
}

/// Refuses actions that would meet in one item of a side that ignores the case
/// of names: two [clashing](super::CaseClash) rows both copied there, or one
/// copied and another deleted, act on the same file.
fn check_case(
    registry: &VfsRegistry,
    items: &[DiffItem],
    left_root: &Location,
    right_root: &Location,
) -> Result<(), Denial> {
    for (side, root, copy_here, copy_away, delete_here) in [
        (
            Side::Left,
            left_root,
            SyncAction::CopyToLeft,
            SyncAction::CopyToRight,
            SyncAction::DeleteLeft,
        ),
        (
            Side::Right,
            right_root,
            SyncAction::CopyToRight,
            SyncAction::CopyToLeft,
            SyncAction::DeleteRight,
        ),
    ] {
        if !items.iter().any(|item| item.action == copy_here) || !ignores_case(registry, root) {
            continue;
        }
        // The rows that write, read or delete on this side, by folded path.
        let mut touched = HashMap::<(Vec<u8>, Vec<usize>), Vec<&DiffItem>>::new();
        for item in items {
            if [copy_here, copy_away, delete_here].contains(&item.action) {
                touched
                    .entry(case_key(item.path_on(side)))
                    .or_default()
                    .push(item);
            }
        }
        for written in items.iter().filter(|item| item.action == copy_here) {
            // The same name in other case, or a folder above under another
            // spelling that is deleted.
            let path = written.path_on(side);
            let other = path.ancestors().find_map(|above| {
                touched.get(&case_key(above))?.iter().find(|other| {
                    if above == path {
                        !std::ptr::eq(**other, written)
                    } else {
                        other.action == delete_here && !path.starts_with(other.path_on(side))
                    }
                })
            });
            if let Some(other) = other {
                let message = if side == Side::Left {
                    // Translators: {first} and {second} are file names.
                    gettext(
                        "{first} and {second} differ only in case, which the left folder does not tell apart: set one of them to Skip",
                    )
                } else {
                    // Translators: {first} and {second} are file names.
                    gettext(
                        "{first} and {second} differ only in case, which the right folder does not tell apart: set one of them to Skip",
                    )
                };
                return Err(Denial {
                    code: DenialCode::NameClash,
                    reason: message.fill(&[
                        ("first", &written.shown_path().display()),
                        ("second", &other.shown_path().display()),
                    ]),
                });
            }
        }
    }
    Ok(())
}

/// Converts chosen row actions into normal copy/delete/mkdir operations, the
/// steps of a [`SyncRun`](super::SyncRun).
pub fn plan_sync(
    items: &[DiffItem],
    left_root: &Location,
    right_root: &Location,
    options: &SyncOptions,
) -> Result<Vec<SyncStep>, SyncPlanError> {
    plan_sync_with(&crate::LocalVfs, items, left_root, right_root, options)
}

/// [`plan_sync`] with `local` as the backend of local files: the registry's
/// ([`VfsRegistry::local`]), so that in an elevated session the checks of local
/// paths (what exists, links on the way of a delete) ask the elevation helper
/// instead of `std::fs`.
pub fn plan_sync_with(
    local: &dyn Vfs,
    items: &[DiffItem],
    left_root: &Location,
    right_root: &Location,
    options: &SyncOptions,
) -> Result<Vec<SyncStep>, SyncPlanError> {
    let native = local.native_paths();
    if native {
        reject_overlapping_local_roots(left_root, right_root)?;
    } else {
        reject_overlapping_lexical_roots(left_root, right_root)?;
    }
    // Folders before what is in them; the rows below a replaced item right
    // after it, so that the steps of a replacement follow each other.
    let replaced = items
        .iter()
        .filter(|item| item.is_replace())
        .map(|item| item.rel_path.as_path())
        .collect::<HashSet<_>>();
    let mut rows = items.iter().collect::<Vec<_>>();
    rows.sort_by_cached_key(|row| {
        let path = row.rel_path.as_path();
        let group = path
            .ancestors()
            .find(|ancestor| replaced.contains(ancestor))
            .unwrap_or(path);
        (path_depth(group), group, path_depth(path), path)
    });
    let tolerance = options.ignore_dst_diff_seconds;
    let mut operations: Vec<SyncStep> = Vec::new();
    let mut directories_to_create = Vec::new();
    // Renames that wait until everything is copied: paths below a renamed
    // folder would not be found, and a replacement is one row's steps.
    let mut renames_last = Vec::new();
    let mut covered = Vec::<(PathBuf, SyncAction)>::new();

    for item in rows {
        validate_relative_path(&item.rel_path)?;
        if item.action == SyncAction::Skip
            || covered
                .iter()
                .any(|(path, action)| *action == item.action && item.rel_path.starts_with(path))
        {
            continue;
        }
        match item.action {
            SyncAction::Skip => {}
            SyncAction::CopyToRight | SyncAction::CopyToLeft => {
                let (source, target_root, source_entry, target_entry) =
                    if item.action == SyncAction::CopyToRight {
                        (
                            left_root,
                            right_root,
                            item.left.as_ref(),
                            item.right.as_ref(),
                        )
                    } else {
                        (
                            right_root,
                            left_root,
                            item.right.as_ref(),
                            item.left.as_ref(),
                        )
                    };
                let source_entry = source_entry
                    .ok_or_else(|| SyncPlanError::UnsafeRelativePath(item.rel_path.clone()))?;
                // The source decides: on a type mismatch the two sides differ.
                let is_directory = source_entry.is_dir();
                let kinds_differ =
                    target_entry.is_some_and(|entry| !same_kind(&source_entry.kind, &entry.kind));
                // Only a row the user resolved as a type mismatch may delete.
                if kinds_differ && !item.is_replace() {
                    return Err(SyncPlanError::TypeMismatch(item.rel_path.clone()));
                }
                let replace = kinds_differ;
                let side = if item.action == SyncAction::CopyToRight {
                    Side::Right
                } else {
                    Side::Left
                };
                let (source_via_link, target_via_link) = if side == Side::Right {
                    (item.left_via_link, item.right_via_link)
                } else {
                    (item.right_via_link, item.left_via_link)
                };
                let source_from = if side == Side::Right {
                    Side::Left
                } else {
                    Side::Right
                };
                let source_location = join_relative(source, item.path_on(source_from))
                    .map_err(|_| SyncPlanError::UnsafeRelativePath(item.rel_path.clone()))?;
                // Where the destination spells it otherwise, that stays.
                let target_location = join_relative(target_root, item.path_on(side))
                    .map_err(|_| SyncPlanError::UnsafeRelativePath(item.rel_path.clone()))?;
                if same_location(&source_location, &target_location, native) {
                    return Err(SyncPlanError::SelfCopy(item.rel_path.clone()));
                }
                // A folder that replaces another type is not listed row by row (the
                // comparison does not descend into a mismatch), so it can only be
                // copied as a whole, which ignores filters and cannot follow links.
                if replace
                    && is_directory
                    && options.recursive
                    && (options.follow_links || options.ignore_hidden || options.masks.is_some())
                    && !items.iter().any(|child| {
                        child.rel_path != item.rel_path
                            && child.rel_path.starts_with(&item.rel_path)
                    })
                {
                    return Err(SyncPlanError::FilteredDirectoryReplace(
                        item.rel_path.clone(),
                    ));
                }
                // Where the pair is spelled differently, the destination takes
                // the source's name once its contents are there.
                let new_name = match item.new_name() {
                    Some(name) => {
                        let path = item.path_on(side).with_file_name(name);
                        Some(join_relative(target_root, &path).map_err(|_| {
                            SyncPlanError::UnsafeRelativePath(item.rel_path.clone())
                        })?)
                    }
                    None => None,
                };
                let rename = |to: Location, copied, check| {
                    SyncStep::new(
                        Rename::new(target_location.clone(), to.clone()),
                        Role::Rename { to, copied },
                        side,
                        item.rel_path.clone(),
                        target_location.clone(),
                        0,
                        check,
                    )
                };
                let source_seen = Seen {
                    at: source_location.clone(),
                    entry: source_entry.clone(),
                    via_link: source_via_link,
                };
                if let Some(to) = new_name.clone()
                    && !replace
                    && let Some(target_entry) = target_entry
                    && (is_directory || item.only_renames())
                {
                    let check = Check {
                        tolerance,
                        source: Some(source_seen.clone()),
                        target: Some(if is_directory {
                            Target::Folder(target_location.clone())
                        } else {
                            Target::Present {
                                seen: Seen {
                                    at: target_location.clone(),
                                    entry: target_entry.clone(),
                                    via_link: target_via_link,
                                },
                                below: None,
                                dated: false,
                            }
                        }),
                    };
                    let step = rename(to, false, check);
                    if is_directory {
                        renames_last.push(step);
                    } else {
                        operations.push(step);
                        continue;
                    }
                }
                if replace && let Some(target_entry) = target_entry {
                    let check = Check {
                        tolerance,
                        source: Some(source_seen.clone()),
                        target: Some(Target::Present {
                            seen: Seen {
                                at: target_location.clone(),
                                entry: target_entry.clone(),
                                via_link: target_via_link,
                            },
                            below: None,
                            dated: target_entry.is_dir(),
                        }),
                    };
                    plan_replace_delete(
                        local,
                        &mut operations,
                        items,
                        item,
                        target_root,
                        target_entry,
                        Role::ReplaceDelete {
                            source: source_location.clone(),
                            kind: source_entry.kind.clone(),
                            old_is_dir: target_entry.is_dir(),
                            recursive: target_entry.is_dir() && options.recursive,
                        },
                        options,
                        check,
                    )?;
                }
                // Structural: only copies to local paths create missing parent
                // folders on the way (`create_dir_all`); elsewhere the parent row
                // must be copied first.
                if (!matches!(target_root, Location::Local(_))
                    || matches!(source_entry.kind, EntryKind::Symlink { .. }))
                    && has_missing_target_ancestor(items, &item.rel_path, item.action)
                {
                    return Err(SyncPlanError::MissingParentForCopy(item.rel_path.clone()));
                }
                // Following links, the walk is the only cycle-safe source of the
                // tree, so directories are never copied wholesale.
                let subtree_matches = !options.follow_links
                    && !options.ignore_hidden
                    && options.masks.is_none()
                    && options.recursive
                    && is_directory
                    // Into a folder that is there, each item is copied by
                    // itself, so that each is looked at.
                    && (replace || target_entry.is_none())
                    && items
                        .iter()
                        .filter(|child| {
                            child.rel_path != item.rel_path
                                && child.rel_path.starts_with(&item.rel_path)
                        })
                        .all(|child| child.action == item.action && !child.is_replace());
                if is_directory && !subtree_matches {
                    let has_selected_descendant = items.iter().any(|child| {
                        child.rel_path != item.rel_path
                            && child.rel_path.starts_with(&item.rel_path)
                            && child.action == item.action
                    });
                    // A folder that cannot be copied whole because
                    // something in it cannot be read is made first, for the
                    // copies below it (not every target makes parents).
                    let make_first = !replace
                        && target_entry.is_none()
                        && has_selected_descendant
                        && unreadable_below(items, &item.rel_path).is_some();
                    if replace || make_first {
                        // The folder takes the place of the deleted entry: create
                        // it now so the rows below it find their parent.
                        if replace && let Some(to) = new_name {
                            renames_last.push(rename(to, true, Check::none()));
                        }
                        operations.push(SyncStep::new(
                            Mkdir::many(vec![target_location.clone()])
                                .like(vec![source_location.clone()], kept_attributes()),
                            Role::Folder,
                            side,
                            item.rel_path.clone(),
                            target_location.clone(),
                            0,
                            Check {
                                tolerance,
                                source: Some(source_seen),
                                target: Some(if replace {
                                    Target::Absent(target_location)
                                } else {
                                    Target::Folder(target_location)
                                }),
                            },
                        ));
                    } else if target_entry.is_none()
                        && !local_folder_exists(local, &target_location)?
                        && !has_selected_descendant
                    {
                        directories_to_create.push(EmptyFolder {
                            source: source_seen,
                            at: target_location,
                            path: item.rel_path.clone(),
                        });
                    }
                } else {
                    let target = match target_entry {
                        Some(entry) if !replace => Target::Present {
                            seen: Seen {
                                at: target_location.clone(),
                                entry: entry.clone(),
                                via_link: target_via_link,
                            },
                            below: None,
                            dated: false,
                        },
                        _ => Target::Absent(target_location.clone()),
                    };
                    let check = Check {
                        tolerance,
                        source: Some(source_seen),
                        target: Some(target),
                    };
                    // Where nothing was, nothing is written over.
                    let conflict_policy = if check.expects_absent().is_some() {
                        crate::ConflictPolicy::Skip
                    } else {
                        crate::ConflictPolicy::Overwrite
                    };
                    let mut copy =
                        Copy::new(vec![source_location.clone()], target_location.clone());
                    copy.options = CopyOptions {
                        exact_destination: true,
                        conflict_policy,
                        ask_blocked: false,
                        mask: None,
                        native_copy: options.native_copy,
                        verify: options.verify,
                        buffer_size: options.buffer_size,
                        // Links left in the rows (dangling, cyclic, remote) are
                        // recreated as links; resolved ones are plain files here.
                        follow_symlinks: options.follow_links && !source_entry.is_link(),
                        ..kept_attributes()
                    };
                    operations.push(SyncStep::new(
                        copy,
                        Role::Copy,
                        side,
                        item.rel_path.clone(),
                        source_location,
                        files_of(items, item, source_side),
                        check,
                    ));
                    if let Some(to) = new_name {
                        let step = rename(to, true, Check::none());
                        if replace {
                            renames_last.push(step);
                        } else {
                            operations.push(step);
                        }
                    }
                    if is_directory {
                        covered.push((item.rel_path.clone(), item.action));
                    }
                }
            }
            SyncAction::DeleteLeft | SyncAction::DeleteRight => {
                let (root, entry) = if item.action == SyncAction::DeleteLeft {
                    (left_root, item.left.as_ref())
                } else {
                    (right_root, item.right.as_ref())
                };
                let entry = entry
                    .ok_or_else(|| SyncPlanError::UnsafeRelativePath(item.rel_path.clone()))?;
                if entry.is_dir() {
                    if let Some(child) = unreadable_below(items, &item.rel_path) {
                        return Err(SyncPlanError::UnreadableInside {
                            path: item.rel_path.clone(),
                            child: child.rel_path.clone(),
                        });
                    }
                    if options.recursive
                        && (options.ignore_hidden
                            || options
                                .masks
                                .as_ref()
                                .is_some_and(|mask| mask.pattern() != "*"))
                    {
                        return Err(SyncPlanError::FilteredDirectoryDelete(
                            item.rel_path.clone(),
                        ));
                    }
                    if items.iter().any(|child| {
                        child.rel_path != item.rel_path
                            && child.rel_path.starts_with(&item.rel_path)
                            && child.action != item.action
                    }) {
                        return Err(SyncPlanError::DirectoryDeleteConflict(
                            item.rel_path.clone(),
                        ));
                    }
                    covered.push((item.rel_path.clone(), item.action));
                }
                let side = if item.action == SyncAction::DeleteLeft {
                    Side::Left
                } else {
                    Side::Right
                };
                let location = join_relative(root, item.path_on(side))
                    .map_err(|_| SyncPlanError::UnsafeRelativePath(item.rel_path.clone()))?;
                if options.follow_links
                    && deletes_through_link(local, root, item.path_on(side), entry.is_dir())
                {
                    return Err(SyncPlanError::DeleteThroughLink(item.rel_path.clone()));
                }
                let via_link = if side == Side::Left {
                    item.left_via_link
                } else {
                    item.right_via_link
                };
                let check = Check {
                    tolerance,
                    source: None,
                    target: Some(Target::Present {
                        seen: Seen {
                            at: location.clone(),
                            entry: entry.clone(),
                            via_link,
                        },
                        below: (entry.is_dir() && options.recursive)
                            .then(|| contents(items, side, item)),
                        dated: false,
                    }),
                };
                operations.push(SyncStep::new(
                    Delete::with_options(
                        vec![location.clone()],
                        DeleteOptions {
                            recursive: entry.is_dir() && options.recursive,
                            mode: DeleteMode::Permanent,
                        },
                    ),
                    Role::Delete,
                    side,
                    item.rel_path.clone(),
                    location,
                    files_of(items, item, source_side),
                    check,
                ));
            }
        }
    }
    if !directories_to_create.is_empty() {
        operations.push(SyncStep::empty_folders(directories_to_create, tolerance));
    }
    // The deepest first: rows go from the top down.
    operations.extend(renames_last.into_iter().rev());
    Ok(operations)
}

/// The entry of a row on `side`, and whether it is a followed link.
fn on_side(row: &DiffItem, side: Side) -> Option<(&Entry, bool)> {
    match side {
        Side::Left => row.left.as_ref().map(|entry| (entry, row.left_via_link)),
        Side::Right => row.right.as_ref().map(|entry| (entry, row.right_via_link)),
    }
}

/// What the comparison saw on `side` in the folder of the row `folder`.
fn contents(items: &[DiffItem], side: Side, folder: &DiffItem) -> Known {
    let mut known = Known::default();
    for row in items {
        if row.rel_path != folder.rel_path
            && row.rel_path.starts_with(&folder.rel_path)
            && let Ok(path) = row.path_on(side).strip_prefix(folder.path_on(side))
            && let Some((entry, via_link)) = on_side(row, side)
        {
            known.add(path, entry.clone(), via_link);
        }
    }
    known
}

/// The entry a row acts on: what it copies, or what it deletes.
fn source_side(row: &DiffItem) -> Option<&Entry> {
    match row.action {
        SyncAction::CopyToRight | SyncAction::DeleteLeft => row.left.as_ref(),
        SyncAction::CopyToLeft | SyncAction::DeleteRight => row.right.as_ref(),
        SyncAction::Skip => None,
    }
}

/// The files the operation on the row `item` stands for, as the progress of a
/// synchronization counts them: the rows at or under it with its action that
/// act on anything but a folder.
fn files_of(
    items: &[DiffItem],
    item: &DiffItem,
    entry: impl Fn(&DiffItem) -> Option<&Entry>,
) -> u64 {
    items
        .iter()
        .filter(|row| row.action == item.action && row.rel_path.starts_with(&item.rel_path))
        .filter(|row| entry(row).is_some_and(|entry| !entry.is_dir()))
        .count() as u64
}

/// Plans the removal of the entry a replace puts a copy in place of (the run
/// deletes it once the copy is there). A folder goes with its contents, so no
/// row below it may copy into or out of it; a link is removed itself, never
/// through its target.
#[allow(clippy::too_many_arguments)]
pub(super) fn plan_replace_delete(
    local: &dyn Vfs,
    operations: &mut Vec<SyncStep>,
    items: &[DiffItem],
    item: &DiffItem,
    target_root: &Location,
    target_entry: &Entry,
    role: Role,
    options: &SyncOptions,
    check: Check,
) -> Result<(), SyncPlanError> {
    if target_entry.is_dir() {
        if let Some(child) = unreadable_below(items, &item.rel_path) {
            return Err(SyncPlanError::UnreadableInside {
                path: item.rel_path.clone(),
                child: child.rel_path.clone(),
            });
        }
        if options.recursive
            && (options.ignore_hidden
                || options
                    .masks
                    .as_ref()
                    .is_some_and(|mask| mask.pattern() != "*"))
        {
            return Err(SyncPlanError::FilteredDirectoryDelete(
                item.rel_path.clone(),
            ));
        }
        if let Some(child) = items.iter().find(|child| {
            child.rel_path != item.rel_path
                && child.rel_path.starts_with(&item.rel_path)
                && child.action != SyncAction::Skip
        }) {
            return Err(SyncPlanError::ReplaceConflict {
                path: item.rel_path.clone(),
                child: child.rel_path.clone(),
            });
        }
    }
    // Part of replacing the item, which is counted with its copy.
    let side = if item.action == SyncAction::CopyToRight {
        Side::Right
    } else {
        Side::Left
    };
    let path = item.path_on(side);
    let location = join_relative(target_root, path)
        .map_err(|_| SyncPlanError::UnsafeRelativePath(item.rel_path.clone()))?;
    if options.follow_links && deletes_through_link(local, target_root, path, target_entry.is_dir())
    {
        return Err(SyncPlanError::DeleteThroughLink(item.rel_path.clone()));
    }
    operations.push(SyncStep::new(
        Delete::with_options(
            vec![location.clone()],
            DeleteOptions {
                recursive: target_entry.is_dir() && options.recursive,
                mode: DeleteMode::Permanent,
            },
        ),
        role,
        side,
        item.rel_path.clone(),
        location,
        0,
        check,
    ));
    Ok(())
}

/// True when deleting `relative` below a local `root` would reach through a
/// symlink: an ancestor is a link, or the entry itself is a link to a directory.
/// Removing a plain link to a file only removes the link, so it is allowed.
pub(super) fn deletes_through_link(
    local: &dyn Vfs,
    root: &Location,
    relative: &Path,
    is_dir: bool,
) -> bool {
    let Location::Local(root) = root else {
        return false;
    };
    let mut current = root.clone();
    let count = relative.components().count();
    for (index, component) in relative.components().enumerate() {
        current.push(component);
        let is_link = if local.native_paths() {
            std::fs::symlink_metadata(&current)
                .is_ok_and(|metadata| metadata.file_type().is_symlink())
        } else {
            // Through the elevation helper; what it cannot look at counts as a
            // link, so nothing is deleted through it.
            local
                .stat(&Location::Local(current.clone()))
                .map_or(true, |entry| entry.is_link())
        };
        if is_link && (index + 1 < count || is_dir) {
            return true;
        }
    }
    false
}

pub(super) fn reject_overlapping_local_roots(
    left_root: &Location,
    right_root: &Location,
) -> Result<(), SyncPlanError> {
    let (Location::Local(left), Location::Local(right)) = (left_root, right_root) else {
        return Ok(());
    };
    let resolved_left = resolved_local_path(left)
        .map_err(|_| SyncPlanError::CannotResolveLocalRoot(left.clone()))?;
    let resolved_right = resolved_local_path(right)
        .map_err(|_| SyncPlanError::CannotResolveLocalRoot(right.clone()))?;
    if resolved_left.starts_with(&resolved_right) || resolved_right.starts_with(&resolved_left) {
        return Err(SyncPlanError::OverlappingLocalRoots(
            left.clone(),
            right.clone(),
        ));
    }
    Ok(())
}

/// [`reject_overlapping_local_roots`] without asking the file system (an elevated
/// session): the paths as written.
pub(super) fn reject_overlapping_lexical_roots(
    left_root: &Location,
    right_root: &Location,
) -> Result<(), SyncPlanError> {
    let (Location::Local(left), Location::Local(right)) = (left_root, right_root) else {
        return Ok(());
    };
    let (lexical_left, lexical_right) = (lexical_path(left), lexical_path(right));
    if lexical_left.starts_with(&lexical_right) || lexical_right.starts_with(&lexical_left) {
        return Err(SyncPlanError::OverlappingLocalRoots(
            left.clone(),
            right.clone(),
        ));
    }
    Ok(())
}

/// `path` made absolute with `.` and `..` removed, without asking the file system.
pub(super) fn lexical_path(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut result = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => {}
            other => result.push(other.as_os_str()),
        }
    }
    result
}

pub(super) fn resolved_local_path(path: &Path) -> Result<PathBuf, std::io::Error> {
    let absolute = std::path::absolute(path)?;
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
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
    Ok(resolved)
}

/// Whether there is a folder at the local `location` (not a link to one).
pub(super) fn local_folder_exists(
    local: &dyn Vfs,
    location: &Location,
) -> Result<bool, SyncPlanError> {
    let Location::Local(path) = location else {
        return Ok(false);
    };
    if !local.native_paths() {
        return match local.stat(location) {
            Ok(entry) => Ok(entry.is_dir()),
            Err(missing) if missing.is_not_found() => Ok(false),
            Err(error) => Err(SyncPlanError::CannotInspectTarget {
                path: path.clone(),
                message: error.to_string(),
            }),
        };
    }
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(SyncPlanError::CannotInspectTarget {
            path: path.clone(),
            message: error.to_string(),
        }),
    }
}

/// What the copies of a synchronization keep, files and folders: their times and
/// permissions, as F5 does (on Windows the attributes, Hidden among them). Not
/// what would stop the next synchronization, which has to write over a copy and
/// into a folder.
pub(super) fn kept_attributes() -> CopyOptions {
    CopyOptions {
        preserve_permissions: true,
        without_read_only: true,
        ..CopyOptions::default()
    }
}

/// A row below `path` that cannot be read.
fn unreadable_below<'a>(items: &'a [DiffItem], path: &Path) -> Option<&'a DiffItem> {
    items.iter().find(|child| {
        child.status == DiffStatus::Unreadable
            && child.rel_path != path
            && child.rel_path.starts_with(path)
    })
}

pub(super) fn has_missing_target_ancestor(
    items: &[DiffItem],
    relative_path: &Path,
    action: SyncAction,
) -> bool {
    let mut ancestor = relative_path.parent();
    while let Some(path) = ancestor {
        if !path.as_os_str().is_empty()
            && items.iter().any(|item| {
                item.rel_path == path
                    && if action == SyncAction::CopyToRight {
                        item.right.is_none()
                    } else {
                        item.left.is_none()
                    }
                    // Made by a step of its own, unless it is not copied.
                    && !(item.action == action && unreadable_below(items, path).is_some())
            })
        {
            return true;
        }
        ancestor = path.parent();
    }
    false
}

pub(super) fn path_depth(path: &Path) -> usize {
    path.components().count()
}

pub(super) fn same_location(left: &Location, right: &Location, native: bool) -> bool {
    if left == right {
        return true;
    }
    match (left, right) {
        (Location::Local(left), Location::Local(right)) if !native => {
            lexical_path(left) == lexical_path(right)
        }
        (Location::Local(left), Location::Local(right)) => left
            .canonicalize()
            .ok()
            .zip(right.canonicalize().ok())
            .is_some_and(|(left, right)| left == right),
        _ => false,
    }
}

pub(super) fn validate_relative_path(path: &Path) -> Result<(), SyncPlanError> {
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(SyncPlanError::UnsafeRelativePath(path.to_path_buf()));
    }
    Ok(())
}

pub(super) fn join_relative(root: &Location, relative: &Path) -> Result<Location, VfsError> {
    validate_relative_path(relative).map_err(|_| VfsError::Unsupported)?;
    match root {
        Location::Local(path) => Ok(Location::Local(path.join(relative))),
        Location::Archive { container, inner } => Ok(Location::Archive {
            container: container.clone(),
            inner: crate::location::ArchivePath(inner.0.join(relative)),
        }),
        Location::Remote { uri } => {
            let mut location = Location::Remote { uri: uri.clone() };
            for component in relative.components() {
                let Component::Normal(name) = component else {
                    return Err(VfsError::Unsupported);
                };
                location = remote_child_location(&location, name)?;
            }
            Ok(location)
        }
        Location::Virtual { .. } => Err(VfsError::Unsupported),
    }
}

pub(crate) fn remote_child_location(parent: &Location, name: &OsStr) -> Result<Location, VfsError> {
    let Location::Remote { uri } = parent else {
        return Err(VfsError::Unsupported);
    };
    let name = name
        .to_str()
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")
        .ok_or(VfsError::Unsupported)?;
    let (base, suffix) = uri
        .find(['?', '#'])
        .map_or((uri.as_str(), ""), |index| uri.split_at(index));
    let scheme_end = base.find("://").ok_or(VfsError::Unsupported)?;
    let authority_start = scheme_end + 3;
    let authority_end = base[authority_start..]
        .find('/')
        .map_or(base.len(), |offset| authority_start + offset);
    // No host is fine before a path (`admin:///etc`, `file:///x`), but not
    // alone (`s3://`, whose child would be a bucket in the host's place).
    let no_host = authority_end == authority_start && !base[authority_start..].starts_with('/');
    if scheme_end == 0 || no_host {
        return Err(VfsError::Unsupported);
    }
    let path_start = authority_end;
    let trimmed_path = base[path_start..].trim_end_matches('/');
    let encoded = percent_encode_segment(name);
    Ok(Location::Remote {
        uri: format!(
            "{}{}/{}{}",
            &base[..path_start],
            trimmed_path,
            encoded,
            suffix
        ),
    })
}

pub(super) fn percent_encode_segment(segment: &str) -> String {
    let mut encoded = String::new();
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}
