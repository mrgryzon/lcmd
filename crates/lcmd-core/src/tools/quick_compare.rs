//! Quick comparison of what two panels show.
//!
//! Two pure functions, no I/O:
//!
//! - [`compare_listings`] ("Compare folders"): matches the entries of two
//!   folder listings by name and says which ones to mark in each panel.
//! - [`pick_pair`] ("Compare by content"): decides which two files the command
//!   compares, from the selections of the two panels.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::vfs::info::same_below_fat_floor;
use crate::{CaseSensitivity, Entry, EntryKey};

/// The entries to mark in each panel after comparing two listings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirDifferences {
    pub left: Vec<EntryKey>,
    pub right: Vec<EntryKey>,
}

impl DirDifferences {
    /// How many entries differ (both sides counted).
    pub fn count(&self) -> usize {
        self.left.len() + self.right.len()
    }

    pub fn is_empty(&self) -> bool {
        self.left.is_empty() && self.right.is_empty()
    }
}

/// The key that makes two names the same entry under `case`.
fn name_key(name: &std::ffi::OsStr, case: CaseSensitivity) -> String {
    let name = name.to_string_lossy();
    match case {
        CaseSensitivity::Sensitive => name.into_owned(),
        CaseSensitivity::Insensitive | CaseSensitivity::InsensitivePreserving => {
            name.to_lowercase()
        }
    }
}

/// How two modification times relate.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Newer {
    Left,
    Right,
    Equal,
    Unknown,
}

fn newer(left: Option<SystemTime>, right: Option<SystemTime>, tolerance: Duration) -> Newer {
    let (Some(left), Some(right)) = (left, right) else {
        return Newer::Unknown;
    };
    match right.duration_since(left) {
        Ok(delta) if delta <= tolerance => Newer::Equal,
        Ok(_) => Newer::Right,
        Err(error) if error.duration() <= tolerance => Newer::Equal,
        Err(_) => Newer::Left,
    }
}

/// Compares two folder listings (no recursion) by name.
///
/// Entries are marked when
/// - they exist on one side only (files and folders);
/// - they are a file on one side and a folder on the other (both);
/// - they are files on both sides and one is newer (the newer one), or the
///   times are equal but the sizes differ (both).
///
/// Folders present on both sides are not compared, and identical files (same
/// time and size) stay unmarked. Times closer than `tolerance` are equal (the
/// coarser modification-time resolution of the two file systems). Names match
/// by `case`. On a side that is a FAT file system (`fat`, left and right) its
/// lowest date (1980-01-01) is the same time as any earlier one on the other
/// side. Without a modification time on a side the sizes decide.
pub fn compare_listings<L, R>(
    left: L,
    right: R,
    case: CaseSensitivity,
    tolerance: Duration,
    fat: [bool; 2],
) -> DirDifferences
where
    L: IntoIterator,
    L::Item: AsRef<Entry>,
    R: IntoIterator,
    R::Item: AsRef<Entry>,
{
    let mut result = DirDifferences::default();
    let mut right_by_name: HashMap<String, Vec<R::Item>> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for entry in right {
        let key = name_key(&entry.as_ref().name, case);
        if !right_by_name.contains_key(&key) {
            order.push(key.clone());
        }
        right_by_name.entry(key).or_default().push(entry);
    }
    let mut matched: std::collections::HashSet<String> = std::collections::HashSet::new();
    for entry in left {
        let left_entry = entry.as_ref();
        let key = name_key(&left_entry.name, case);
        // The first left entry of a name pairs with the first right one; any
        // further entry whose name folds to the same key has no partner.
        let partner = if matched.insert(key.clone()) {
            right_by_name.get(&key).and_then(|list| list.first())
        } else {
            None
        };
        let Some(partner) = partner else {
            result.left.push(left_entry.key());
            continue;
        };
        let right_entry = partner.as_ref();
        match (left_entry.is_dir_like(), right_entry.is_dir_like()) {
            (true, true) => {}
            (false, false) => match if same_below_fat_floor(
                left_entry.modified,
                right_entry.modified,
                fat,
                tolerance,
            ) {
                Newer::Equal
            } else {
                newer(left_entry.modified, right_entry.modified, tolerance)
            } {
                Newer::Left => result.left.push(left_entry.key()),
                Newer::Right => result.right.push(right_entry.key()),
                Newer::Equal | Newer::Unknown => {
                    if left_entry.size != right_entry.size {
                        result.left.push(left_entry.key());
                        result.right.push(right_entry.key());
                    }
                }
            },
            _ => {
                result.left.push(left_entry.key());
                result.right.push(right_entry.key());
            }
        }
    }
    // Right entries without a partner: unseen names, and the extra entries of a
    // name that folds together.
    for key in order {
        let Some(list) = right_by_name.get(&key) else {
            continue;
        };
        let skip = usize::from(matched.contains(&key));
        for entry in list.iter().skip(skip) {
            result.right.push(entry.as_ref().key());
        }
    }
    result
}

/// Why no pair of files could be chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairError {
    /// Nothing usable is selected, and the other panel has no file of the name.
    NothingSelected,
    /// More than two files are marked, or several in the other panel.
    TooManySelected,
    /// A folder was chosen (compared by content they cannot be).
    Folder,
}

/// Chooses the two files "Compare by content" compares. `active` and `other`
/// are what each panel operates on (its marked entries, else the cursor entry),
/// `other_folder` is the listing of the other panel. Returns `(left, right)`,
/// where `active_is_left` says which side the active panel is on.
///
/// 1. exactly two files in the active panel: those two;
/// 2. one file in the active panel and one in the other panel;
/// 3. one file in the active panel and the other panel has no file selected:
///    the file of the same name in the other panel's folder.
pub fn pick_pair(
    active: &[Arc<Entry>],
    other: &[Arc<Entry>],
    other_folder: &[Arc<Entry>],
    case: CaseSensitivity,
    active_is_left: bool,
) -> Result<(Arc<Entry>, Arc<Entry>), PairError> {
    let ordered = |first: Arc<Entry>, second: Arc<Entry>| {
        if active_is_left {
            (first, second)
        } else {
            (second, first)
        }
    };
    match active {
        [] => Err(PairError::NothingSelected),
        [one, two] => {
            if one.is_dir_like() || two.is_dir_like() {
                return Err(PairError::Folder);
            }
            // Two files of one panel keep their listing order, whatever the side.
            Ok((one.clone(), two.clone()))
        }
        [one] => {
            if one.is_dir_like() {
                return Err(PairError::Folder);
            }
            let counterpart = match other {
                [] => {
                    let key = name_key(&one.name, case);
                    other_folder
                        .iter()
                        .find(|entry| !entry.is_dir_like() && name_key(&entry.name, case) == key)
                        .cloned()
                        .ok_or(PairError::NothingSelected)?
                }
                [file] if file.is_dir_like() => {
                    // A folder under the other cursor: the file of the same name
                    // may still be there.
                    let key = name_key(&one.name, case);
                    other_folder
                        .iter()
                        .find(|entry| !entry.is_dir_like() && name_key(&entry.name, case) == key)
                        .cloned()
                        .ok_or(PairError::Folder)?
                }
                [file] => file.clone(),
                _ => return Err(PairError::TooManySelected),
            };
            Ok(ordered(one.clone(), counterpart))
        }
        _ => Err(PairError::TooManySelected),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Attrs, EntryKind, Location, Properties};
    use std::time::UNIX_EPOCH;

    const NONE: Duration = Duration::ZERO;

    fn make(name: &str, kind: EntryKind, size: u64, secs: u64, dir: &str) -> Entry {
        Entry {
            name: name.into(),
            location: Location::local(format!("/{dir}/{name}")),
            kind,
            size: Some(size),
            modified: Some(UNIX_EPOCH + Duration::from_secs(secs)),
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: Properties::default(),
        }
    }

    fn file(name: &str, size: u64, secs: u64, dir: &str) -> Arc<Entry> {
        Arc::new(make(name, EntryKind::File, size, secs, dir))
    }

    fn folder(name: &str, secs: u64, dir: &str) -> Arc<Entry> {
        Arc::new(make(name, EntryKind::Dir, 0, secs, dir))
    }

    fn names(keys: &[EntryKey]) -> Vec<String> {
        let mut names: Vec<String> = keys
            .iter()
            .map(|key| key.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn run(
        left: &[Arc<Entry>],
        right: &[Arc<Entry>],
        case: CaseSensitivity,
        tolerance: Duration,
    ) -> (Vec<String>, Vec<String>) {
        let result = compare_listings(left, right, case, tolerance, [false; 2]);
        (names(&result.left), names(&result.right))
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn listings_mark_exactly_the_differences() {
        struct Case {
            what: &'static str,
            left: Vec<Arc<Entry>>,
            right: Vec<Arc<Entry>>,
            marked: (&'static [&'static str], &'static [&'static str]),
        }
        let cases = [
            Case {
                what: "file only on the left",
                left: vec![file("a", 1, 10, "l")],
                right: vec![],
                marked: (&["a"], &[]),
            },
            Case {
                what: "file only on the right",
                left: vec![],
                right: vec![file("a", 1, 10, "r")],
                marked: (&[], &["a"]),
            },
            Case {
                what: "left is newer",
                left: vec![file("a", 1, 20, "l")],
                right: vec![file("a", 1, 10, "r")],
                marked: (&["a"], &[]),
            },
            Case {
                what: "right is newer",
                left: vec![file("a", 1, 10, "l")],
                right: vec![file("a", 1, 20, "r")],
                marked: (&[], &["a"]),
            },
            Case {
                what: "newer wins whatever the sizes",
                left: vec![file("a", 5, 20, "l")],
                right: vec![file("a", 1, 10, "r")],
                marked: (&["a"], &[]),
            },
            Case {
                what: "same time, different size marks both",
                left: vec![file("a", 1, 10, "l")],
                right: vec![file("a", 2, 10, "r")],
                marked: (&["a"], &["a"]),
            },
            Case {
                what: "identical files stay unmarked",
                left: vec![file("a", 1, 10, "l")],
                right: vec![file("a", 1, 10, "r")],
                marked: (&[], &[]),
            },
            Case {
                what: "folders on both sides are not compared",
                left: vec![folder("d", 10, "l")],
                right: vec![folder("d", 99, "r")],
                marked: (&[], &[]),
            },
            Case {
                what: "folders on one side are marked",
                left: vec![folder("d", 10, "l")],
                right: vec![folder("e", 10, "r")],
                marked: (&["d"], &["e"]),
            },
            Case {
                what: "file against folder marks both",
                left: vec![file("x", 1, 10, "l")],
                right: vec![folder("x", 10, "r")],
                marked: (&["x"], &["x"]),
            },
            Case {
                what: "a mix",
                left: vec![
                    file("same", 3, 5, "l"),
                    file("old", 3, 5, "l"),
                    file("only-l", 1, 1, "l"),
                    folder("dir", 1, "l"),
                ],
                right: vec![
                    file("same", 3, 5, "r"),
                    file("old", 3, 9, "r"),
                    file("only-r", 1, 1, "r"),
                    folder("dir", 1, "r"),
                ],
                marked: (&["only-l"], &["old", "only-r"]),
            },
            Case {
                what: "empty listings",
                left: vec![],
                right: vec![],
                marked: (&[], &[]),
            },
        ];
        for case in cases {
            let (left, right) = run(&case.left, &case.right, CaseSensitivity::Sensitive, NONE);
            assert_eq!(left, strings(case.marked.0), "{}: left", case.what);
            assert_eq!(right, strings(case.marked.1), "{}: right", case.what);
        }
    }

    #[test]
    fn names_match_by_the_case_rules_of_the_file_system() {
        let left = [file("Readme.TXT", 1, 10, "l"), file("x", 1, 10, "l")];
        let right = [file("readme.txt", 1, 10, "r"), file("X", 1, 10, "r")];
        // Case-sensitive: four unmatched entries.
        let (l, r) = run(&left, &right, CaseSensitivity::Sensitive, NONE);
        assert_eq!(
            (l, r),
            (strings(&["Readme.TXT", "x"]), strings(&["X", "readme.txt"]))
        );
        // Case-insensitive: they are the same files, identical.
        for case in [
            CaseSensitivity::Insensitive,
            CaseSensitivity::InsensitivePreserving,
        ] {
            let (l, r) = run(&left, &right, case, NONE);
            assert!(l.is_empty() && r.is_empty(), "{case:?}: {l:?} {r:?}");
        }
        // A difference is still found across the case.
        let newer_right = [file("README.txt", 1, 99, "r")];
        let (l, r) = run(
            &[file("readme.TXT", 1, 10, "l")],
            &newer_right,
            CaseSensitivity::Insensitive,
            NONE,
        );
        assert_eq!((l, r), (vec![], strings(&["README.txt"])));
        // Two names that fold together on one side: one pairs, one has no partner.
        let (l, r) = run(
            &[file("a", 1, 1, "l"), file("A", 1, 1, "l")],
            &[file("a", 1, 1, "r")],
            CaseSensitivity::Insensitive,
            NONE,
        );
        assert_eq!((l, r), (strings(&["A"]), vec![]));
    }

    #[test]
    fn times_within_the_resolution_are_equal() {
        let left = [file("a", 1, 10, "l")];
        let right = [file("a", 1, 11, "r")];
        assert_eq!(
            run(&left, &right, CaseSensitivity::Sensitive, NONE),
            (vec![], strings(&["a"]))
        );
        assert_eq!(
            run(
                &left,
                &right,
                CaseSensitivity::Sensitive,
                Duration::from_secs(2)
            ),
            (vec![], vec![])
        );
        // Within the resolution the sizes still decide.
        let bigger = [file("a", 9, 11, "r")];
        assert_eq!(
            run(
                &left,
                &bigger,
                CaseSensitivity::Sensitive,
                Duration::from_secs(2)
            ),
            (strings(&["a"]), strings(&["a"]))
        );
    }

    #[test]
    fn a_missing_time_falls_back_to_the_size() {
        let mut no_time = make("a", EntryKind::File, 1, 0, "r");
        no_time.modified = None;
        let same = [Arc::new(no_time.clone())];
        let left = [file("a", 1, 10, "l")];
        assert_eq!(
            run(&left, &same, CaseSensitivity::Sensitive, NONE),
            (vec![], vec![])
        );
        no_time.size = Some(2);
        let other = [Arc::new(no_time)];
        assert_eq!(
            run(&left, &other, CaseSensitivity::Sensitive, NONE),
            (strings(&["a"]), strings(&["a"]))
        );
    }

    #[test]
    fn symbolic_links_to_folders_count_as_folders() {
        let link = |dir: &str| {
            Arc::new(make(
                "l",
                EntryKind::Symlink {
                    target: "t".into(),
                    broken: false,
                    to_dir: true,
                },
                0,
                1,
                dir,
            ))
        };
        let (l, r) = run(
            &[link("l")],
            &[folder("l", 5, "r")],
            CaseSensitivity::Sensitive,
            NONE,
        );
        assert!(l.is_empty() && r.is_empty());
    }

    fn pair_names(
        result: Result<(Arc<Entry>, Arc<Entry>), PairError>,
    ) -> Result<(String, String), PairError> {
        result.map(|(left, right)| (left.location.to_string(), right.location.to_string()))
    }

    #[test]
    fn the_pair_comes_from_the_selections() {
        let a = file("a", 1, 1, "l");
        let b = file("b", 1, 1, "l");
        let c = file("c", 1, 1, "r");
        let a_right = file("a", 2, 2, "r");
        let right_folder = [Arc::clone(&c), Arc::clone(&a_right)];
        let pick = |active: &[&Arc<Entry>], other: &[&Arc<Entry>], left: bool| {
            let own = |list: &[&Arc<Entry>]| list.iter().map(|e| Arc::clone(e)).collect::<Vec<_>>();
            pair_names(pick_pair(
                &own(active),
                &own(other),
                &right_folder,
                CaseSensitivity::Sensitive,
                left,
            ))
        };
        let path = |entry: &Arc<Entry>| entry.location.to_string();
        // Two marked files of the active panel.
        assert_eq!(pick(&[&a, &b], &[], true), Ok((path(&a), path(&b))));
        // One file in each panel: the sides follow the panels.
        assert_eq!(pick(&[&a], &[&c], true), Ok((path(&a), path(&c))));
        assert_eq!(pick(&[&a], &[&c], false), Ok((path(&c), path(&a))));
        // Nothing selected in the other panel: the file of the same name.
        assert_eq!(pick(&[&a], &[], true), Ok((path(&a), path(&a_right))));
        // No file of that name there.
        assert_eq!(pick(&[&b], &[], true), Err(PairError::NothingSelected));
        // The cursor of the other panel is on a folder: same name still works.
        let dir = folder("sub", 1, "r");
        assert_eq!(pick(&[&a], &[&dir], true), Ok((path(&a), path(&a_right))));
        assert_eq!(pick(&[&b], &[&dir], true), Err(PairError::Folder));
        // Errors.
        assert_eq!(pick(&[], &[&c], true), Err(PairError::NothingSelected));
        assert_eq!(
            pick(&[&a, &b, &c], &[], true),
            Err(PairError::TooManySelected)
        );
        assert_eq!(
            pick(&[&a], &[&c, &a_right], true),
            Err(PairError::TooManySelected)
        );
        assert_eq!(pick(&[&dir], &[&c], true), Err(PairError::Folder));
        assert_eq!(pick(&[&a, &dir], &[], true), Err(PairError::Folder));
    }

    #[test]
    fn the_same_name_follows_the_case_rules() {
        let a = file("Notes.txt", 1, 1, "l");
        let other = file("notes.TXT", 1, 1, "r");
        let folder_listing = [other.clone()];
        let sensitive = pick_pair(
            std::slice::from_ref(&a),
            &[],
            &folder_listing,
            CaseSensitivity::Sensitive,
            true,
        );
        assert_eq!(sensitive.unwrap_err(), PairError::NothingSelected);
        let insensitive = pick_pair(
            &[a],
            &[],
            &folder_listing,
            CaseSensitivity::InsensitivePreserving,
            true,
        )
        .unwrap();
        assert_eq!(insensitive.1.name, other.name);
    }

    #[test]
    fn a_fat_side_does_not_mark_the_lowest_date_as_newer() {
        let (old, floor) = ([file("a", 1, 100, "l")], [file("a", 1, 315_532_800, "r")]);
        let compare = |fat| {
            compare_listings(
                &old,
                &floor,
                CaseSensitivity::Sensitive,
                Duration::ZERO,
                fat,
            )
            .count()
        };
        assert_eq!(compare([false, true]), 0);
        assert_eq!(compare([false, false]), 1);
        assert_eq!(compare([true, false]), 1);
    }
}
