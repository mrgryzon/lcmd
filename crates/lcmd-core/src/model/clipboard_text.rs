//! The text "Copy names" and "Copy full paths" put on the clipboard: one line per
//! item, in the order of the panel.

use crate::Entry;

/// What to write for each entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextKind {
    /// The file name only.
    Names,
    /// The full path of local items; for remote and archive items the location as
    /// the panel shows it (a URI, `archive.zip!inner/path`).
    Paths,
}

/// The lines for `entries`, joined with `\n` and without a trailing newline, and
/// how many items they describe. The ".." entry of a folder never counts.
#[must_use]
pub fn entries_text<'a>(
    entries: impl IntoIterator<Item = &'a Entry>,
    kind: TextKind,
) -> (String, usize) {
    let lines: Vec<String> = entries
        .into_iter()
        .filter(|entry| entry.name != "..")
        .map(|entry| match kind {
            TextKind::Names => entry.name.to_string_lossy().into_owned(),
            TextKind::Paths => entry.location.to_string(),
        })
        .collect();
    (lines.join("\n"), lines.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Attrs, EntryKind, Location};

    fn entry(name: &str, location: Location) -> Entry {
        Entry {
            name: name.into(),
            location,
            kind: EntryKind::File,
            size: None,
            modified: None,
            created: None,
            attrs: Attrs::default(),
            content_type: None,
            extra: crate::Properties::default(),
        }
    }

    #[test]
    fn names_and_paths_one_per_line() {
        let entries = [
            entry("a.txt", Location::local("/x/a.txt")),
            entry("b c", Location::local("/x/b c")),
        ];
        assert_eq!(
            entries_text(&entries, TextKind::Names),
            ("a.txt\nb c".to_owned(), 2)
        );
        assert_eq!(
            entries_text(&entries, TextKind::Paths),
            ("/x/a.txt\n/x/b c".to_owned(), 2)
        );
    }

    #[test]
    fn the_parent_entry_is_skipped() {
        let entries = [
            entry("..", Location::local("/")),
            entry("only", Location::local("/x/only")),
        ];
        assert_eq!(
            entries_text(&entries, TextKind::Paths),
            ("/x/only".to_owned(), 1)
        );
        assert_eq!(
            entries_text(&entries[..1], TextKind::Names),
            (String::new(), 0)
        );
    }

    #[test]
    fn remote_and_archive_items_show_their_location() {
        let archive = Location::Archive {
            container: Box::new(Location::local("/x/a.zip")),
            inner: crate::location::ArchivePath("dir/f.txt".into()),
        };
        let entries = [
            entry(
                "r.txt",
                Location::Remote {
                    uri: "sftp://host/dir/r.txt".into(),
                },
            ),
            entry("f.txt", archive),
        ];
        assert_eq!(
            entries_text(&entries, TextKind::Paths).0,
            "sftp://host/dir/r.txt\n/x/a.zip!dir/f.txt"
        );
        assert_eq!(entries_text(&entries, TextKind::Names).0, "r.txt\nf.txt");
    }

    #[test]
    fn empty_input_gives_no_text() {
        assert_eq!(
            entries_text(std::iter::empty(), TextKind::Names),
            (String::new(), 0)
        );
    }
}
