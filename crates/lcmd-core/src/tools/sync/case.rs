//! Names that differ only in case, where a side does not tell them apart.
//!
//! Where either side ignores case (a FAT drive, a Windows share, NTFS), the
//! comparison takes such names for one item: `File.txt` on the left and
//! `file.txt` on the right are one row, and copying keeps the spelling of the
//! destination. A side that does tell them apart may hold several (`a.txt` and
//! `A.txt`): the one spelled exactly like the other side's is paired, and the
//! rest are [clashes](CaseClash) that are never copied over the pair.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use crate::Location;
use crate::name_order::NameOrder;
use crate::ops::archive::fold_path;
use crate::vfs::{CaseSensitivity, VfsRegistry};

/// Why a row of one side only is not simply copied: its name differs only in
/// case from others, which a side does not tell apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaseClash {
    /// The path of one of those others: on the other side, or on the row's own
    /// side when the other side has none of them.
    pub other: PathBuf,
    /// Whether the row may be copied to the other side (nothing is there that
    /// it would write over).
    pub copy: bool,
    /// Whether the row may be deleted on its side.
    pub delete: bool,
}

/// Whether the file system of `root` takes names that differ only in case for
/// one. May block like [`VfsRegistry::info`].
pub(super) fn ignores_case(registry: &VfsRegistry, root: &Location) -> bool {
    registry.info(root).traits.case != CaseSensitivity::Sensitive
}

/// What is equal for two paths that a file system ignoring case takes for
/// one: the folding of [`fold_path`], but never of names of different lengths
/// (`ß` folds to `ss`, which no file system takes for one name).
pub(super) fn case_key(path: &Path) -> (Vec<u8>, Vec<usize>) {
    let lengths = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_string_lossy().chars().count()),
            _ => None,
        })
        .collect();
    (fold_path(path), lengths)
}

/// The names of one row, and why it is not paired.
pub(super) struct Matched {
    pub(super) left: Option<OsString>,
    pub(super) right: Option<OsString>,
    /// The other name, whether it may be copied and whether deleted.
    pub(super) clash: Option<(OsString, bool, bool)>,
}

impl Matched {
    /// The name the row is listed by.
    fn name(&self) -> &OsStr {
        self.left
            .as_deref()
            .or(self.right.as_deref())
            .unwrap_or_default()
    }
}

/// Puts the names of two folders together: equal names, and where a side
/// ignores case (`ignores`, left and right) those that differ only in case.
pub(super) fn match_names<'a>(
    left: impl Iterator<Item = &'a OsString>,
    right: impl Iterator<Item = &'a OsString>,
    ignores: [bool; 2],
) -> Vec<Matched> {
    let folds = ignores[0] || ignores[1];
    let mut groups = BTreeMap::<_, [BTreeSet<&OsString>; 2]>::new();
    let names = left
        .map(|name| (0, name))
        .chain(right.map(|name| (1, name)));
    for (side, name) in names {
        let key = if folds {
            case_key(Path::new(name))
        } else {
            (name.as_encoded_bytes().to_vec(), Vec::new())
        };
        groups.entry(key).or_default()[side].insert(name);
    }
    let mut rows = Vec::new();
    for [left, right] in groups.into_values() {
        match_group(&left, &right, ignores, &mut rows);
    }
    // The order of the rows of a folder, as in the panels.
    let order = NameOrder::current();
    rows.sort_by(|a, b| order.compare_names(a.name(), b.name(), true));
    rows
}

/// The rows of the names that differ only in case.
fn match_group(
    left: &BTreeSet<&OsString>,
    right: &BTreeSet<&OsString>,
    ignores: [bool; 2],
    rows: &mut Vec<Matched>,
) {
    let row = |left: Option<&OsString>, right: Option<&OsString>| Matched {
        left: left.cloned(),
        right: right.cloned(),
        clash: None,
    };
    let exact: BTreeSet<_> = left.intersection(right).copied().collect();
    rows.extend(exact.iter().map(|&name| row(Some(name), Some(name))));
    let rest = [left, right].map(|names| {
        names
            .iter()
            .copied()
            .filter(|name| !exact.contains(name))
            .collect::<Vec<_>>()
    });
    if exact.is_empty() && left.len() == 1 && right.len() == 1 {
        rows.push(row(rest[0].first().copied(), rest[1].first().copied()));
        return;
    }
    let sides = [left, right];
    for side in [0, 1] {
        let other = 1 - side;
        for &name in &rest[side] {
            let clash = if let Some(&opposite) = exact.first().or_else(|| sides[other].first()) {
                // Copying it would write over what the other side has.
                Some((opposite.clone(), false, ignores[other] && !ignores[side]))
            } else if ignores[other]
                && let Some(&sibling) = sides[side].iter().find(|&&sibling| sibling != name)
            {
                // Nothing to write over, but only one of them can be there.
                Some((sibling.clone(), true, true))
            } else {
                None
            };
            let (left, right) = if side == 0 {
                (Some(name), None)
            } else {
                (None, Some(name))
            };
            rows.push(Matched {
                clash,
                ..row(left, right)
            });
        }
    }
}
