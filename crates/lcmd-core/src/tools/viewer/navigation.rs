//! Which file the viewer shows next: the order of the panel it was opened
//! from, without folders, restricted to the marked files when there are any.

use std::sync::Arc;

use crate::Location;
use crate::entry::{Entry, EntryKind};
use crate::state::MarkSet;

/// Whether the viewer can show `entry`: a file, or a link to one that works.
/// Folders (also links to folders), broken links and special files are not.
#[must_use]
pub fn is_viewable(entry: &Entry) -> bool {
    match entry.kind {
        EntryKind::File => true,
        EntryKind::Symlink {
            broken,
            to_dir: false,
            ..
        } => !broken,
        EntryKind::Dir | EntryKind::Symlink { .. } | EntryKind::Special => false,
    }
}

/// Whether the file name is that of a picture the viewer shows as an image
/// (the full-screen slideshow steps over every other file, without reading it).
#[must_use]
pub fn is_image_name(name: &std::ffi::OsStr) -> bool {
    crate::image::is_picture_name(name)
}

/// The file after (`forward`) or before the one at `current` in `entries`,
/// the entries of a panel in the order it shows them (sorted, filtered, with
/// or without hidden files). Folders are skipped. When any file is marked,
/// only marked files are visited, as in Total Commander's Lister. There is
/// no wrap-around: `None` at the first or last file.
///
/// `current` may be a folder or an unmarked file (a Quick View on the cursor
/// row): the search starts at its position. `None` too when `current` is not
/// among `entries`.
#[must_use]
pub fn adjacent_file<'a>(
    entries: &'a [Arc<Entry>],
    marks: &MarkSet,
    current: &Location,
    forward: bool,
) -> Option<&'a Arc<Entry>> {
    adjacent_matching(entries, marks, current, forward, |_| true)
}

/// As [`adjacent_file`], visiting only the files `matches` accepts.
#[must_use]
pub fn adjacent_matching<'a>(
    entries: &'a [Arc<Entry>],
    marks: &MarkSet,
    current: &Location,
    forward: bool,
    matches: impl Fn(&Entry) -> bool,
) -> Option<&'a Arc<Entry>> {
    let position = entries
        .iter()
        .position(|entry| entry.location == *current)?;
    let only_marked = entries
        .iter()
        .any(|entry| is_viewable(entry) && marks.contains(&entry.key()));
    let wanted = |entry: &&'a Arc<Entry>| {
        is_viewable(entry) && (!only_marked || marks.contains(&entry.key())) && matches(entry)
    };
    if forward {
        entries[position + 1..].iter().find(wanted)
    } else {
        entries[..position].iter().rev().find(wanted)
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;
    use crate::entry::Attrs;

    fn entry(name: &str, kind: EntryKind) -> Arc<Entry> {
        Arc::new(Entry {
            name: OsString::from(name),
            location: Location::local(format!("/dir/{name}")),
            kind,
            size: Some(1),
            modified: None,
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        })
    }

    fn file(name: &str) -> Arc<Entry> {
        entry(name, EntryKind::File)
    }

    fn at(name: &str) -> Location {
        Location::local(format!("/dir/{name}"))
    }

    fn next(entries: &[Arc<Entry>], marks: &MarkSet, from: &str, forward: bool) -> Option<String> {
        adjacent_file(entries, marks, &at(from), forward)
            .map(|entry| entry.name.to_string_lossy().into_owned())
    }

    fn mark(entries: &[Arc<Entry>], names: &[&str]) -> MarkSet {
        let mut marks = MarkSet::default();
        for entry in entries {
            if names.iter().any(|name| entry.name == *name) {
                marks.set(entry.key(), true);
            }
        }
        marks
    }

    #[test]
    fn steps_through_the_panel_order_without_wrapping() {
        // Not alphabetical: the panel's order is what counts.
        let entries = [file("c"), file("a"), file("b")];
        let none = MarkSet::default();
        assert_eq!(next(&entries, &none, "c", true).as_deref(), Some("a"));
        assert_eq!(next(&entries, &none, "a", true).as_deref(), Some("b"));
        assert_eq!(next(&entries, &none, "b", true), None);
        assert_eq!(next(&entries, &none, "b", false).as_deref(), Some("a"));
        assert_eq!(next(&entries, &none, "c", false), None);
    }

    #[test]
    fn folders_and_unreadable_entries_are_skipped() {
        let entries = [
            file("a"),
            entry("dir", EntryKind::Dir),
            entry(
                "to-dir",
                EntryKind::Symlink {
                    target: "x".into(),
                    broken: false,
                    to_dir: true,
                },
            ),
            entry(
                "broken",
                EntryKind::Symlink {
                    target: "x".into(),
                    broken: true,
                    to_dir: false,
                },
            ),
            entry("fifo", EntryKind::Special),
            entry(
                "link",
                EntryKind::Symlink {
                    target: "a".into(),
                    broken: false,
                    to_dir: false,
                },
            ),
            file("b"),
        ];
        let none = MarkSet::default();
        assert_eq!(next(&entries, &none, "a", true).as_deref(), Some("link"));
        assert_eq!(next(&entries, &none, "link", true).as_deref(), Some("b"));
        assert_eq!(next(&entries, &none, "b", false).as_deref(), Some("link"));
        assert_eq!(next(&entries, &none, "link", false).as_deref(), Some("a"));
    }

    #[test]
    fn marked_files_only_when_there_are_marks() {
        let entries = [file("a"), file("b"), file("c"), file("d"), file("e")];
        let marks = mark(&entries, &["b", "d"]);
        assert_eq!(next(&entries, &marks, "b", true).as_deref(), Some("d"));
        assert_eq!(next(&entries, &marks, "d", true), None);
        assert_eq!(next(&entries, &marks, "d", false).as_deref(), Some("b"));
        assert_eq!(next(&entries, &marks, "b", false), None);
        // Opened on an unmarked file: the marked ones around it are visited.
        assert_eq!(next(&entries, &marks, "c", true).as_deref(), Some("d"));
        assert_eq!(next(&entries, &marks, "c", false).as_deref(), Some("b"));
        assert_eq!(next(&entries, &marks, "a", true).as_deref(), Some("b"));
        assert_eq!(next(&entries, &marks, "e", true), None);
    }

    #[test]
    fn marked_folders_do_not_restrict_the_files() {
        let entries = [file("a"), entry("dir", EntryKind::Dir), file("b")];
        let marks = mark(&entries, &["dir"]);
        assert_eq!(next(&entries, &marks, "a", true).as_deref(), Some("b"));
    }

    #[test]
    fn the_cursor_may_be_on_a_folder() {
        let entries = [file("a"), entry("dir", EntryKind::Dir), file("b")];
        let none = MarkSet::default();
        assert_eq!(next(&entries, &none, "dir", true).as_deref(), Some("b"));
        assert_eq!(next(&entries, &none, "dir", false).as_deref(), Some("a"));
    }

    #[test]
    fn nothing_for_an_unknown_current_or_an_empty_list() {
        let entries = [file("a"), file("b")];
        let none = MarkSet::default();
        assert_eq!(next(&entries, &none, "zzz", true), None);
        assert_eq!(next(&[], &none, "a", true), None);
        assert_eq!(next(&entries[..1], &none, "a", true), None);
        assert_eq!(next(&entries[..1], &none, "a", false), None);
    }

    #[test]
    fn pictures_are_known_by_their_names() {
        for name in [
            "a.png", "B.JPG", "c.jpeg", "d.Gif", "e.webp", "f.bmp", "g.avif", "h.JXL", "i.heic",
            "j.svg",
        ] {
            assert!(is_image_name(name.as_ref()), "{name}");
        }
        for name in ["a.txt", "png", ".png", "a.png.txt", "a.nef", "a"] {
            assert!(!is_image_name(name.as_ref()), "{name}");
        }
    }

    #[test]
    fn a_filter_skips_files_and_keeps_the_marked_rule() {
        let entries = [
            file("a.png"),
            file("b.txt"),
            entry("c.png", EntryKind::Dir),
            file("d.png"),
            file("e.png"),
        ];
        let picture = |entry: &Entry| is_image_name(&entry.name);
        let step = |marks: &MarkSet, from: usize, forward| {
            adjacent_matching(&entries, marks, &entries[from].location, forward, picture)
                .map(|entry| entry.name.to_string_lossy().into_owned())
        };
        let mut marks = MarkSet::default();
        assert_eq!(step(&marks, 0, true).as_deref(), Some("d.png"));
        assert_eq!(step(&marks, 3, false).as_deref(), Some("a.png"));
        assert_eq!(step(&marks, 4, true), None);
        // Marked files restrict the pictures as they restrict all files.
        marks.set(entries[1].key(), true);
        marks.set(entries[4].key(), true);
        assert_eq!(step(&marks, 0, true).as_deref(), Some("e.png"));
    }
}
