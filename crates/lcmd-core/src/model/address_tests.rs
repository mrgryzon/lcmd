use std::collections::HashMap;
use std::path::PathBuf;

use super::{Probed, archive_address};
use crate::location::{ArchivePath, Location};

fn member(container: Location, inner: &str) -> Location {
    Location::Archive {
        container: Box::new(container),
        inner: ArchivePath(inner.into()),
    }
}

/// Reads `text` against the places of `world`, written as they are shown.
fn read(text: &str, world: &[(Location, Probed)]) -> Option<(Location, Probed)> {
    let world: HashMap<_, _> = world.iter().cloned().collect();
    archive_address(
        text,
        |head| PathBuf::from(head),
        |location| world.get(location).copied().unwrap_or(Probed::Missing),
    )
}

#[test]
fn a_shown_address_is_read_back_exactly() {
    let zip = Location::local("/t/a.zip");
    let folder = member(zip.clone(), "dir/sub");
    let file = member(zip.clone(), "dir/sub/f.txt");
    let root = member(zip.clone(), "");
    let world = [
        (zip, Probed::Archive),
        (root.clone(), Probed::Folder),
        (folder.clone(), Probed::Folder),
        (file.clone(), Probed::File),
    ];
    for (location, found) in [
        (root, Probed::Folder),
        (folder, Probed::Folder),
        (file, Probed::File),
    ] {
        assert_eq!(read(&location.to_string(), &world), Some((location, found)));
    }
    assert_eq!(read("/t/a.zip!nothing", &world), None);
    assert_eq!(read("/t/a.zip!../etc", &world), None);
    assert_eq!(read("/t/other.zip!dir", &world), None);
    assert_eq!(read("/t/a.zip", &world), None);
}

#[test]
fn exclamation_marks_and_percent_signs_are_part_of_names() {
    let zip = Location::local("/t/wow!/100%.zip");
    let folder = member(zip.clone(), "a!b/c%20d");
    let world = [(zip, Probed::Archive), (folder.clone(), Probed::Folder)];
    assert_eq!(
        read("/t/wow!/100%.zip!a!b/c%20d", &world),
        Some((folder, Probed::Folder))
    );
}

#[test]
fn nested_archives_are_followed_and_a_name_with_the_mark_wins() {
    let outer = Location::local("/t/o.zip");
    let nested = member(outer.clone(), "in.zip");
    let deep = member(nested.clone(), "dir");
    let mut world = vec![
        (outer.clone(), Probed::Archive),
        (nested.clone(), Probed::Archive),
        (deep.clone(), Probed::Folder),
    ];
    assert_eq!(
        read(&deep.to_string(), &world),
        Some((deep, Probed::Folder))
    );
    let named = member(outer, "in.zip!dir");
    world.push((named.clone(), Probed::Folder));
    assert_eq!(
        read("/t/o.zip!in.zip!dir", &world),
        Some((named, Probed::Folder))
    );
}

#[test]
fn an_archive_that_cannot_be_read_is_still_opened() {
    let zip = Location::local("/t/secret.7z");
    let folder = member(zip.clone(), "dir");
    let world = [(zip, Probed::Archive), (folder.clone(), Probed::Unreadable)];
    assert_eq!(
        read("/t/secret.7z!dir", &world),
        Some((folder, Probed::Unreadable))
    );
}
