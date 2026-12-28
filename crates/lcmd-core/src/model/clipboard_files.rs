//! Copy, cut, paste and drag of files: what a selection puts on the clipboard
//! and whether a drop between two places moves or copies.

use std::path::PathBuf;

use crate::location::percent_decode;
use crate::{Location, parent_location};

/// What a selection offers to the clipboard or a drag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileSelection {
    /// Nothing that can be copied (no items, or only rows that stand for no
    /// file).
    Nothing,
    /// Only local files: other programs get them too.
    Local(Vec<PathBuf>),
    /// Archive members or files on servers, alone or mixed with local files.
    /// Only lcmd can take them; the local ones are not offered to others on
    /// their own, which would silently copy or move a part of the selection.
    Internal(Vec<Location>),
}

#[must_use]
pub fn file_selection<'a>(locations: impl IntoIterator<Item = &'a Location>) -> FileSelection {
    let locations: Vec<&Location> = locations
        .into_iter()
        .filter(|location| !matches!(location, Location::Virtual { .. }))
        .collect();
    if locations.is_empty() {
        return FileSelection::Nothing;
    }
    let local: Vec<PathBuf> = locations
        .iter()
        .filter_map(|location| match location {
            Location::Local(path) => Some(path.clone()),
            _ => None,
        })
        .collect();
    // Windows: other programs are handed a path without `\\?\`, which for a
    // name ending in a dot or space is another file; such a file stays lcmd's.
    let odd = |path: &PathBuf| {
        cfg!(windows) && crate::platform::winpath::needs_verbatim(&path.to_string_lossy())
    };
    if local.len() == locations.len() && !local.iter().any(odd) {
        FileSelection::Local(local)
    } else {
        FileSelection::Internal(locations.into_iter().cloned().collect())
    }
}

/// The server (and for SMB and AFP the share, for cloud storage the bucket or
/// container) a URI is on.
fn remote_place(uri: &str) -> String {
    if let Ok(cloud) = crate::network::CloudUri::parse(uri) {
        return format!(
            "{:?}\n{}\n{}",
            cloud.provider, cloud.account, cloud.container
        );
    }
    let Some((scheme, rest)) = uri.split_once("://") else {
        return uri.to_owned();
    };
    let mut parts = rest.split('/');
    let authority = parts.next().unwrap_or_default();
    let share = match scheme {
        "smb" | "afp" => parts.next().unwrap_or_default(),
        _ => "",
    };
    format!("{scheme}\n{authority}\n{share}")
}

/// Whether an archive member or server file and `target` are on the same place:
/// the same archive, or the same server. A drag between different places
/// copies by default. Two local paths are not judged here (the file system
/// decides).
#[must_use]
pub fn same_place(source: &Location, target: &Location) -> bool {
    match (source, target) {
        (
            Location::Archive { container, .. },
            Location::Archive {
                container: other, ..
            },
        ) => container == other,
        (Location::Remote { uri }, Location::Remote { uri: other }) => {
            remote_place(uri) == remote_place(other)
        }
        _ => false,
    }
}

/// A URI without the differences that do not name another folder.
fn normal_uri(location: &Location) -> Option<String> {
    match location {
        Location::Remote { uri } => Some(percent_decode(uri.trim_end_matches('/'))),
        _ => None,
    }
}

/// Whether `source` already is an entry of `folder`, so that moving it there
/// changes nothing. Server URIs are compared decoded: the same folder can be
/// written with different escapes, and a move of a file onto itself must not
/// reach the job as a conflict (overwriting, then removing the source, would
/// lose the file).
#[must_use]
pub fn already_in(source: &Location, folder: &Location) -> bool {
    let Some(parent) = parent_location(source) else {
        return false;
    };
    match (normal_uri(&parent), normal_uri(folder)) {
        (Some(parent), Some(folder)) => parent == folder,
        _ => parent == *folder,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::location::ArchivePath;

    fn local(path: &str) -> Location {
        Location::local(path)
    }

    fn remote(uri: &str) -> Location {
        Location::Remote { uri: uri.into() }
    }

    fn member(archive: &str, inner: &str) -> Location {
        Location::Archive {
            container: Box::new(local(archive)),
            inner: ArchivePath(inner.into()),
        }
    }

    #[test]
    fn a_selection_is_local_internal_or_nothing() {
        let virtual_row = Location::Virtual { id: "x".into() };
        assert_eq!(file_selection([]), FileSelection::Nothing);
        assert_eq!(file_selection([&virtual_row]), FileSelection::Nothing);
        assert_eq!(
            file_selection([&local("/a"), &local("/b")]),
            FileSelection::Local(vec![
                Path::new("/a").to_path_buf(),
                Path::new("/b").to_path_buf()
            ])
        );
        let mixed = [local("/a"), member("/z.zip", "b")];
        assert_eq!(
            file_selection(&mixed),
            FileSelection::Internal(mixed.to_vec())
        );
        let server = [remote("sftp://host/a")];
        assert_eq!(
            file_selection(&server),
            FileSelection::Internal(server.to_vec())
        );
    }

    #[test]
    fn same_place_is_the_same_archive_or_server() {
        let cases = [
            (member("/a.zip", "x"), member("/a.zip", "d/y"), true),
            (member("/a.zip", "x"), member("/b.zip", ""), false),
            (member("/a.zip", "x"), local("/"), false),
            (remote("sftp://u@h/a"), remote("sftp://u@h/b/c"), true),
            (remote("sftp://u@h/a"), remote("sftp://v@h/a"), false),
            (remote("sftp://h/a"), remote("ftp://h/a"), false),
            (remote("smb://h/one/a"), remote("smb://h/two"), false),
            (remote("smb://h/one/a"), remote("smb://h/one"), true),
            (remote("s3://bucket/a"), remote("s3://bucket/d/"), true),
            (remote("s3://bucket/a"), remote("s3://other/"), false),
            (remote("file:///a"), local("/"), false),
            (local("/a"), local("/"), false),
        ];
        for (source, target, expected) in cases {
            assert_eq!(same_place(&source, &target), expected, "{source} {target}");
        }
    }

    #[test]
    fn an_item_of_the_target_folder_is_recognised() {
        let cases = [
            (local("/a/b"), local("/a"), true),
            (local("/a/b"), local("/"), false),
            (member("/a.zip", "x"), member("/a.zip", ""), true),
            (member("/a.zip", "d/x"), member("/a.zip", "d"), true),
            (member("/a.zip", "d/x"), member("/a.zip", ""), false),
            (remote("sftp://h/d/x"), remote("sftp://h/d/"), true),
            (remote("file:///a%20b/x"), remote("file:///a b"), true),
            (remote("sftp://h/d/x"), remote("sftp://h/e"), false),
        ];
        for (source, folder, expected) in cases {
            assert_eq!(already_in(&source, &folder), expected, "{source} {folder}");
        }
    }
}
