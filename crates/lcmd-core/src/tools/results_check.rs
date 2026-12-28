//! Which rows of a results list (search results, duplicates, disk usage) no
//! longer exist. A results list is a snapshot: nothing watches its files, so
//! its rows are looked at again after an operation, when the list comes on
//! show and when its window becomes active.

use std::collections::{HashMap, HashSet};

use crate::{Entry, Location, duplicates};

/// How many rows on a server (or a network mount) are asked for when a list
/// comes on show. A longer list is not: each row costs a round trip.
pub const SLOW_ROWS_WHEN_SHOWN: usize = 100;

/// Why the rows are looked at, which says how much it may cost.
#[derive(Clone, Copy, Debug)]
pub enum Look<'a> {
    /// lcmd changed or removed these items (and what is in them).
    Operation(&'a HashSet<Location>),
    /// The list came on show.
    Shown,
    /// The window became active: as often as the user switches windows.
    Activated,
}

/// Whether `location` is one of `touched` or lies in one of them.
fn is_touched(location: &Location, touched: &HashSet<Location>) -> bool {
    let mut at = Some(location.clone());
    while let Some(location) = at {
        if touched.contains(&location) {
            return true;
        }
        at = crate::parent_location(&location);
    }
    false
}

/// The rows of `rows` that are gone. `slow` says whether asking for a location
/// takes a round trip to a server; `missing` whether it certainly does not
/// exist (`false` when that cannot be told: the row stays). Both may block.
///
/// A row in an archive is asked for itself only when an operation touched it;
/// otherwise only whether the archive is still there.
pub fn gone(
    rows: &[Entry],
    look: Look<'_>,
    slow: impl Fn(&Location) -> bool,
    missing: impl Fn(&Location) -> bool,
) -> HashSet<Location> {
    // What is asked for each row.
    let asked: Vec<(&Location, Location, bool)> = rows
        .iter()
        .map(|row| {
            let touched =
                matches!(look, Look::Operation(touched) if is_touched(&row.location, touched));
            let probe = match (
                &row.location,
                crate::ops::archive::archive_root(&row.location),
            ) {
                (Location::Archive { .. }, Some(container)) if !touched => {
                    Location::local(container)
                }
                _ => row.location.clone(),
            };
            (&row.location, probe, touched)
        })
        .collect();
    let slow: Vec<bool> = asked.iter().map(|(_, probe, _)| slow(probe)).collect();
    let few = slow.iter().filter(|slow| **slow).count() <= SLOW_ROWS_WHEN_SHOWN;
    // Once each: the members of one archive share their question.
    let mut answers: HashMap<Location, bool> = HashMap::new();
    asked
        .into_iter()
        .zip(slow)
        .filter_map(|((row, probe, touched), slow)| {
            let ask = !slow
                || match look {
                    Look::Operation(_) => touched,
                    Look::Shown => few,
                    Look::Activated => false,
                };
            if !ask {
                return None;
            }
            let gone = *answers
                .entry(probe.clone())
                .or_insert_with(|| missing(&probe));
            gone.then(|| row.clone())
        })
        .collect()
}

/// Takes the rows at `gone` out of a results list and returns them. In a list of
/// duplicates the last file of a group goes too: it has no twin any more.
pub fn drop_rows<S: std::hash::BuildHasher>(
    rows: &mut Vec<Entry>,
    gone: &HashSet<Location, S>,
) -> Vec<Entry> {
    let (mut dropped, mut kept): (Vec<Entry>, Vec<Entry>) = std::mem::take(rows)
        .into_iter()
        .partition(|row| gone.contains(&row.location));
    if !dropped.is_empty() {
        let lost: HashSet<u64> = dropped.iter().filter_map(duplicates::group_of).collect();
        let mut left: HashMap<u64, usize> = HashMap::new();
        for group in kept.iter().filter_map(duplicates::group_of) {
            *left.entry(group).or_default() += 1;
        }
        let (lonely, others): (Vec<Entry>, Vec<Entry>) = kept.into_iter().partition(|row| {
            duplicates::group_of(row)
                .is_some_and(|group| lost.contains(&group) && left.get(&group) == Some(&1))
        });
        dropped.extend(lonely);
        kept = others;
    }
    *rows = kept;
    dropped
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn row(path: &str) -> Entry {
        let location = if path.contains("://") {
            Location::Remote { uri: path.into() }
        } else {
            Location::local(path)
        };
        Entry {
            name: path.rsplit('/').next().unwrap_or_default().into(),
            location,
            kind: crate::EntryKind::File,
            size: Some(1),
            modified: None,
            created: None,
            attrs: crate::Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        }
    }

    fn slow(location: &Location) -> bool {
        matches!(location, Location::Remote { .. })
    }

    /// The locations asked for, with everything missing.
    fn asked(rows: &[Entry], look: Look<'_>) -> Vec<Location> {
        let asked = RefCell::new(Vec::new());
        gone(rows, look, slow, |location| {
            asked.borrow_mut().push(location.clone());
            true
        });
        asked.into_inner()
    }

    #[test]
    fn a_server_is_not_asked_when_the_window_becomes_active() {
        let rows = [row("/a/one"), row("sftp://host/a/two")];
        assert_eq!(asked(&rows, Look::Activated), [Location::local("/a/one")]);
        assert_eq!(asked(&rows, Look::Shown).len(), 2);
    }

    #[test]
    fn a_long_list_on_a_server_is_not_asked_for_when_shown() {
        let rows: Vec<Entry> = (0..=SLOW_ROWS_WHEN_SHOWN)
            .map(|index| row(&format!("sftp://host/a/{index}")))
            .collect();
        assert_eq!(asked(&rows, Look::Shown), Vec::<Location>::new());
        assert_eq!(asked(&rows[1..], Look::Shown).len(), SLOW_ROWS_WHEN_SHOWN);
    }

    #[test]
    fn after_an_operation_a_server_is_asked_for_what_it_touched() {
        let rows = [
            row("sftp://host/a/folder/one"),
            row("sftp://host/a/two"),
            row("sftp://host/a/other"),
        ];
        let touched: HashSet<Location> = ["sftp://host/a/folder", "sftp://host/a/two"]
            .into_iter()
            .map(|uri| Location::Remote { uri: uri.into() })
            .collect();
        assert_eq!(
            asked(&rows, Look::Operation(&touched)),
            [rows[0].location.clone(), rows[1].location.clone()]
        );
    }

    #[test]
    fn what_cannot_be_told_stays() {
        let rows = [row("/a/one"), row("/a/two")];
        let found = gone(&rows, Look::Shown, slow, |location| {
            *location == Location::local("/a/two")
        });
        assert_eq!(found, HashSet::from([Location::local("/a/two")]));
    }

    #[test]
    fn a_duplicate_without_a_twin_leaves_with_the_gone_one() {
        let grouped = |path: &str, group: u64| {
            let mut entry = row(path);
            entry.extra = crate::Properties::new([(
                crate::PropertyKey::from_static(duplicates::keys::GROUP),
                crate::PropertyValue::UInt(group),
            )]);
            entry
        };
        let mut rows = vec![
            grouped("/a/1", 1),
            grouped("/a/2", 1),
            grouped("/b/1", 2),
            grouped("/b/2", 2),
            grouped("/b/3", 2),
        ];
        let gone = HashSet::from([Location::local("/a/2"), Location::local("/b/3")]);
        let dropped = drop_rows(&mut rows, &gone);
        let paths = |rows: &[Entry]| {
            rows.iter()
                .map(|row| row.location.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            paths(&rows),
            [Location::local("/b/1"), Location::local("/b/2")]
        );
        assert_eq!(dropped.len(), 3);
    }
}
