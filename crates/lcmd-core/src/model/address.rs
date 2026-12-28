//! Addresses typed or pasted into the path bar that need the file system to be
//! read before they mean something. No GTK.
//!
//! A place inside an archive is shown and copied as `archive!folder` (see
//! [`Location`]'s `Display`), nested archives as `outer!inner.zip!folder`. A
//! `!` is an ordinary character in file names too, so the text alone does not
//! say where the archive's name ends: [`archive_address`] asks a probe.

use std::path::{Component, Path, PathBuf};

use crate::location::{ArchivePath, Location};

/// What the probe of [`archive_address`] found at a location.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probed {
    Folder,
    /// A file that is no archive.
    File,
    /// A file that is browsed like a folder.
    Archive,
    Missing,
    /// It cannot be told: a password is needed, the archive is damaged, …
    /// Opening it shows why.
    Unreadable,
}

/// The place inside an archive that `text` addresses, and what is there; `None`
/// when no reading of the text names something. `container` turns the text
/// before a `!` into the path of a local file; `probe` looks at a location.
/// The readings are tried from the shortest archive name to the longest.
pub fn archive_address(
    text: &str,
    container: impl Fn(&str) -> PathBuf,
    probe: impl Fn(&Location) -> Probed,
) -> Option<(Location, Probed)> {
    text.match_indices('!')
        .filter(|(index, _)| *index > 0)
        .find_map(|(index, _)| {
            let outer = Location::local(container(&text[..index]));
            (probe(&outer) == Probed::Archive)
                .then(|| inside(&outer, &text[index + 1..], &probe))
                .flatten()
        })
}

fn inside(
    archive: &Location,
    text: &str,
    probe: &impl Fn(&Location) -> Probed,
) -> Option<(Location, Probed)> {
    let member = |text: &str| {
        member_path(text).map(|path| Location::Archive {
            container: Box::new(archive.clone()),
            inner: ArchivePath(path),
        })
    };
    // A name with a `!` in it wins over a nested archive.
    if let Some(location) = member(text) {
        let found = probe(&location);
        if found != Probed::Missing {
            return Some((location, found));
        }
    }
    text.match_indices('!')
        .filter(|(index, _)| *index > 0)
        .find_map(|(index, _)| {
            let nested = member(&text[..index])?;
            (probe(&nested) == Probed::Archive)
                .then(|| inside(&nested, &text[index + 1..], probe))
                .flatten()
        })
}

/// The path of a member of an archive, without `.` parts and with `..` taken
/// out; `None` when it would leave the archive.
fn member_path(text: &str) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    for component in Path::new(text).components() {
        match component {
            Component::Normal(name) => path.push(name),
            Component::CurDir | Component::RootDir => {}
            Component::ParentDir if path.pop() => {}
            _ => return None,
        }
    }
    Some(path)
}

#[cfg(test)]
#[path = "address_tests.rs"]
mod tests;
