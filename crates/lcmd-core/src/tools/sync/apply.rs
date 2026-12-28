use std::io::Read;

use super::{DiffItem, SyncAction, default_action};
use crate::vfs::{CancelToken, Vfs};
use crate::{Entry, Location, VfsError};

/// Result of [`apply_action`]: how many of the requested rows were changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyOutcome {
    /// Rows on which the action is valid (and was set).
    pub applied: usize,
    /// Rows requested (indices that exist in the list).
    pub total: usize,
    /// Rows below a replaced folder that were set to skip because the folder is
    /// deleted (they cannot copy into or out of it).
    pub skipped: Vec<usize>,
}

/// Sets `action` on the rows at `indices`, only where it is valid. `None`
/// restores each row's engine-suggested default. Out-of-range and repeated
/// indices are ignored.
pub fn apply_action(
    items: &mut [DiffItem],
    indices: &[usize],
    action: Option<SyncAction>,
) -> ApplyOutcome {
    let mut seen = std::collections::BTreeSet::new();
    let mut outcome = ApplyOutcome {
        applied: 0,
        total: 0,
        skipped: Vec::new(),
    };
    for &index in indices {
        let Some(item) = items.get_mut(index) else {
            continue;
        };
        if !seen.insert(index) {
            continue;
        }
        outcome.total += 1;
        let wanted = action.unwrap_or_else(|| default_action(item.status));
        if item.allows(wanted) {
            item.action = wanted;
            outcome.applied += 1;
        }
    }
    for &index in &seen {
        for child in skip_replaced_children(items, index) {
            if !outcome.skipped.contains(&child) {
                outcome.skipped.push(child);
            }
        }
    }
    outcome.skipped.sort_unstable();
    outcome
}

/// When row `index` replaces a folder, sets the rows below it to skip (they
/// would copy into or out of a folder that is deleted) and returns their indices.
pub(super) fn skip_replaced_children(items: &mut [DiffItem], index: usize) -> Vec<usize> {
    let Some(item) = items.get(index) else {
        return Vec::new();
    };
    if !item.is_replace() || !item.replace_target().is_some_and(Entry::is_dir) {
        return Vec::new();
    }
    let parent = item.rel_path.clone();
    let mut skipped = Vec::new();
    for (position, child) in items.iter_mut().enumerate() {
        if child.rel_path != parent
            && child.rel_path.starts_with(&parent)
            && child.action != SyncAction::Skip
        {
            child.action = SyncAction::Skip;
            skipped.push(position);
        }
    }
    skipped
}

pub(super) fn hash_file(
    vfs: &dyn Vfs,
    location: &Location,
    cancel: &CancelToken,
) -> Result<[u8; 32], VfsError> {
    let mut input = vfs.open_read_with_cancel(location, cancel)?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        check_cancelled(cancel)?;
        let count = input
            .read(&mut buffer)
            .map_err(|error| VfsError::from_io(&location.to_string(), error))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    check_cancelled(cancel)?;
    Ok(*hasher.finalize().as_bytes())
}

pub(super) fn check_cancelled(cancel: &CancelToken) -> Result<(), VfsError> {
    if cancel.is_cancelled() {
        Err(VfsError::Cancelled)
    } else {
        Ok(())
    }
}
