//! Logic of the user-editable Places bookmarks (the list stored in
//! `places.bookmarks`): adding, labelling, removing and reordering, and the
//! mapping between a bookmark's location text and a [`Location`].

use std::path::{Path, PathBuf};

use crate::i18n::gettext;
use crate::{BookmarkConfig, Location};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BookmarkError {
    /// The location is empty or not a local path or remote URI.
    InvalidLocation,
    /// The URI has a password in it, which is never saved in the configuration.
    Password,
    /// The location is already bookmarked (at this index).
    Duplicate(usize),
    /// No bookmark at this index.
    NoSuchBookmark,
}

impl std::fmt::Display for BookmarkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidLocation => f.write_str(&gettext(
                "Only local folders and remote locations can be bookmarked",
            )),
            Self::Password => f.write_str(&gettext(
                "A bookmark cannot contain a password: remove it from the address",
            )),
            Self::Duplicate(_) => f.write_str(&gettext("This location is already bookmarked")),
            Self::NoSuchBookmark => f.write_str(&gettext("The bookmark no longer exists")),
        }
    }
}

impl std::error::Error for BookmarkError {}

/// The bookmark text for a location, if it can be bookmarked (local paths and
/// remote URIs; archives and virtual locations cannot).
pub fn location_text(location: &Location) -> Option<String> {
    match location {
        Location::Local(path) => Some(path.to_string_lossy().into_owned()),
        // Saved with the real host, never a key file's SSH alias.
        Location::Remote { uri } => Some(crate::network::ssh_alias::to_real_uri(uri)),
        Location::Archive { .. } | Location::Virtual { .. } => None,
    }
}

/// The root of a mounted drive or share: a local mount point, or the URI of a
/// `GVfs` mount.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MountRoot {
    Local(PathBuf),
    Remote(String),
}

/// Whether `location` is the mount's root or inside it (an archive counts by
/// the location holding it).
#[must_use]
pub fn is_on_mount(location: &Location, mount: &MountRoot) -> bool {
    match (location, mount) {
        (Location::Local(path), MountRoot::Local(root)) => path.starts_with(root),
        (Location::Remote { uri }, MountRoot::Remote(root)) => {
            let root = root.trim_end_matches('/');
            uri.strip_prefix(root)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        }
        (Location::Archive { container, .. }, _) => is_on_mount(container, mount),
        _ => false,
    }
}

/// Whether a directory only holds mount points (`/run/media/<user>`,
/// `/media/<user>`, `/mnt`): nobody wants to land there.
fn holds_mount_points(path: &Path) -> bool {
    let depth = path.components().count();
    path == Path::new("/")
        || path == Path::new("/run")
        || path == Path::new("/mnt")
        || (path.starts_with("/run/media") && depth <= 4)
        || (path.starts_with("/media") && depth <= 3)
}

/// Where a panel that shows `location` goes when `mount` goes away: the
/// nearest ancestor of a local mount point that still exists (`exists`) and
/// is a real folder (not a directory that only holds mount points), else
/// `home`. `None` when the location is not on the mount.
pub fn fallback_after_unmount(
    location: &Location,
    mount: &MountRoot,
    home: &Path,
    exists: impl Fn(&Path) -> bool,
) -> Option<Location> {
    if !is_on_mount(location, mount) {
        return None;
    }
    if let MountRoot::Local(root) = mount {
        let nearest = root
            .ancestors()
            .skip(1)
            .find(|ancestor| !holds_mount_points(ancestor) && exists(ancestor));
        if let Some(nearest) = nearest {
            return Some(Location::Local(nearest.to_path_buf()));
        }
    }
    Some(Location::Local(home.to_path_buf()))
}

/// The location a bookmark leads to; `file://` URIs become local paths.
pub fn to_location(text: &str) -> Option<Location> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(rest) = text.strip_prefix("file://") {
        let path = percent_decode(rest.strip_prefix("localhost").unwrap_or(rest));
        // `file:///C:/x` names `C:\x`.
        let path = match path.strip_prefix('/') {
            Some(drive_path) if crate::platform::winpath::starts_with_drive(drive_path) => {
                drive_path.to_owned()
            }
            _ => path,
        };
        return local_path(&path);
    }
    if text.contains("://") {
        // A location with a key file is opened through its alias.
        return Some(Location::Remote {
            uri: crate::network::ssh_alias::to_mount_uri(text),
        });
    }
    local_path(text)
}

/// Gives bookmarks saved with a key file's SSH alias (by a development
/// build) their real host back; returns whether any changed.
pub fn real_bookmarks(bookmarks: &mut [BookmarkConfig]) -> bool {
    let mut changed = false;
    for bookmark in bookmarks {
        let real = crate::network::ssh_alias::to_real_uri(&bookmark.location);
        if real != bookmark.location {
            bookmark.location = real;
            changed = true;
        }
    }
    changed
}

/// A rooted or absolute path (`/x`, and on Windows `C:\x` and `\\server\share`).
fn local_path(text: &str) -> Option<Location> {
    let path = PathBuf::from(text);
    (text.starts_with('/') || path.is_absolute()).then_some(Location::Local(path))
}

/// How a Places entry relates to the folder a panel shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceMatch {
    /// The entry is the panel's folder itself.
    Exact,
    /// The panel is in a subfolder of the entry, `depth` levels below the
    /// filesystem root (or the URI's host), so deeper entries are closer.
    Inside(usize),
}

/// Relation of one place to one location: equal (trailing slashes and
/// `file://` spelling do not matter; remote URIs compare as text), a folder
/// above it, or unrelated.
fn relation(place: &Location, current: &Location) -> Option<PlaceMatch> {
    match (place, current) {
        (Location::Local(place), Location::Local(current)) => {
            if place == current {
                Some(PlaceMatch::Exact)
            } else if current.starts_with(place) {
                Some(PlaceMatch::Inside(place.components().count()))
            } else {
                None
            }
        }
        (Location::Remote { uri: place }, Location::Remote { uri: current }) => {
            let (place, current) = (place.trim_end_matches('/'), current.trim_end_matches('/'));
            if place == current {
                Some(PlaceMatch::Exact)
            } else if current
                .strip_prefix(place)
                .is_some_and(|rest| rest.starts_with('/'))
            {
                Some(PlaceMatch::Inside(place.matches('/').count()))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Which of `places` to mark as the panel's current location. `currents`
/// holds the spellings of that location (as shown, and with symlinks
/// resolved). Entries equal to it are [`PlaceMatch::Exact`]; when there are
/// none, the deepest entries that contain it are [`PlaceMatch::Inside`] (a
/// weaker marker, so that a panel in a subfolder still shows where it
/// belongs); everything else is `None`. The result has one item per place.
#[must_use]
pub fn place_markers(
    places: &[Option<Location>],
    currents: &[Location],
) -> Vec<Option<PlaceMatch>> {
    let found = places
        .iter()
        .map(|place| {
            let place = place.as_ref()?;
            currents
                .iter()
                .filter_map(|current| relation(place, current))
                .max_by_key(|found| match found {
                    PlaceMatch::Exact => usize::MAX,
                    PlaceMatch::Inside(depth) => *depth,
                })
        })
        .collect::<Vec<_>>();
    if found.contains(&Some(PlaceMatch::Exact)) {
        return found
            .into_iter()
            .map(|found| found.filter(|found| *found == PlaceMatch::Exact))
            .collect();
    }
    let deepest = found
        .iter()
        .filter_map(|found| match found {
            Some(PlaceMatch::Inside(depth)) => Some(*depth),
            _ => None,
        })
        .max();
    found
        .into_iter()
        .map(|found| {
            found.filter(
                |found| matches!(found, PlaceMatch::Inside(depth) if Some(*depth) == deepest),
            )
        })
        .collect()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(value) = text
                .get(index + 1..index + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(value);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether the bookmark points at a remote URI rather than a local path.
pub fn is_remote(bookmark: &BookmarkConfig) -> bool {
    matches!(
        to_location(&bookmark.location),
        Some(Location::Remote { .. })
    )
}

/// The name shown for a bookmark: its label, else the last component of its
/// location.
pub fn display_name(bookmark: &BookmarkConfig) -> String {
    let label = bookmark.label.trim();
    if !label.is_empty() {
        return label.to_owned();
    }
    default_label(&bookmark.location)
}

/// A label derived from a location: its last path component, the host of a
/// bare remote URI, or `/` for the root.
pub fn default_label(location: &str) -> String {
    let trimmed = location.trim().trim_end_matches('/');
    let name = trimmed
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty() && !name.ends_with(':'))
        .map(percent_decode);
    match name {
        Some(name) => name,
        None if location.contains("://") => trimmed
            .split_once("://")
            .map_or_else(|| location.to_owned(), |(_, host)| host.to_owned()),
        None => "/".to_owned(),
    }
}

/// Whether a URI names a password in front of its host.
fn has_password(location: &str) -> bool {
    location.split_once("://").is_some_and(|(_, rest)| {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        authority
            .rsplit_once('@')
            .is_some_and(|(user, _)| user.contains(':'))
    })
}

/// Appends a bookmark; returns its index. The location must be a local
/// absolute path or a URI without a password, and unique. An empty label is
/// allowed.
pub fn add(
    bookmarks: &mut Vec<BookmarkConfig>,
    location: &str,
    label: &str,
) -> Result<usize, BookmarkError> {
    let location = location.trim();
    let normalized = normalize(location).ok_or(BookmarkError::InvalidLocation)?;
    if has_password(&normalized) {
        return Err(BookmarkError::Password);
    }
    if let Some(index) = bookmarks
        .iter()
        .position(|existing| normalize(&existing.location).as_deref() == Some(&normalized))
    {
        return Err(BookmarkError::Duplicate(index));
    }
    bookmarks.push(BookmarkConfig {
        location: normalized,
        label: label.trim().to_owned(),
    });
    Ok(bookmarks.len() - 1)
}

/// Comparison form of a location: no trailing slash (except the root).
fn normalize(location: &str) -> Option<String> {
    let location = location.trim();
    to_location(location)?;
    let trimmed = location.trim_end_matches('/');
    Some(if trimmed.is_empty() || trimmed.ends_with(':') {
        location.to_owned()
    } else {
        trimmed.to_owned()
    })
}

/// Sets a bookmark's label (empty clears it).
pub fn rename(
    bookmarks: &mut [BookmarkConfig],
    index: usize,
    label: &str,
) -> Result<(), BookmarkError> {
    let bookmark = bookmarks
        .get_mut(index)
        .ok_or(BookmarkError::NoSuchBookmark)?;
    label.trim().clone_into(&mut bookmark.label);
    Ok(())
}

/// Removes a bookmark and returns it.
pub fn remove(
    bookmarks: &mut Vec<BookmarkConfig>,
    index: usize,
) -> Result<BookmarkConfig, BookmarkError> {
    if index >= bookmarks.len() {
        return Err(BookmarkError::NoSuchBookmark);
    }
    Ok(bookmarks.remove(index))
}

/// Moves a bookmark one place up (`delta` < 0) or down; returns its new
/// index. Moving past either end leaves it where it is.
pub fn move_by(
    bookmarks: &mut [BookmarkConfig],
    index: usize,
    delta: isize,
) -> Result<usize, BookmarkError> {
    if index >= bookmarks.len() {
        return Err(BookmarkError::NoSuchBookmark);
    }
    let Some(target) = index
        .checked_add_signed(delta)
        .filter(|target| *target < bookmarks.len())
    else {
        return Ok(index);
    };
    bookmarks.swap(index, target);
    Ok(target)
}

#[cfg(test)]
mod tests {
    #[test]
    fn bookmarks_save_the_real_host_and_open_through_the_alias() {
        let (alias, real) = crate::network::ssh_alias::set_test_registry();
        let aliased = Location::Remote {
            uri: format!("{alias}/srv"),
        };
        assert_eq!(location_text(&aliased), Some(format!("{real}/srv")));
        assert_eq!(to_location(&format!("{real}/srv")), Some(aliased));

        // A bookmark saved with an alias by a development build is repaired.
        let mut bookmarks = vec![
            BookmarkConfig {
                location: format!("{alias}/old"),
                label: "Old".to_owned(),
            },
            BookmarkConfig {
                location: "/home".to_owned(),
                label: "Home".to_owned(),
            },
        ];
        assert!(real_bookmarks(&mut bookmarks));
        assert_eq!(bookmarks[0].location, format!("{real}/old"));
        assert_eq!(bookmarks[1].location, "/home");
        assert!(!real_bookmarks(&mut bookmarks));
    }

    use super::*;

    fn bookmark(location: &str, label: &str) -> BookmarkConfig {
        BookmarkConfig {
            location: location.to_owned(),
            label: label.to_owned(),
        }
    }

    #[test]
    fn add_refuses_a_password_in_a_uri() {
        let mut bookmarks = Vec::new();
        for location in [
            "sftp://bob:secret@example.invalid/x",
            "ftp://bob:@example.invalid",
            "davs://a@b:secret@example.invalid/x",
        ] {
            assert_eq!(
                add(&mut bookmarks, location, ""),
                Err(BookmarkError::Password),
                "{location}"
            );
        }
        assert_eq!(bookmarks.len(), 0);
        for location in [
            "sftp://bob@example.invalid:22/a:b@c",
            "sftp://example.invalid:2222",
            "/tmp/a:b@c",
        ] {
            assert!(add(&mut bookmarks, location, "").is_ok(), "{location}");
        }
    }

    #[test]
    fn add_validates_and_rejects_duplicates() {
        let mut list = Vec::new();
        assert_eq!(add(&mut list, "/srv/data/", " Data "), Ok(0));
        assert_eq!(list, [bookmark("/srv/data", "Data")]);
        assert_eq!(add(&mut list, "sftp://host/share", ""), Ok(1));
        assert_eq!(
            add(&mut list, "/srv/data", "again"),
            Err(BookmarkError::Duplicate(0))
        );
        assert_eq!(
            add(&mut list, "relative/dir", ""),
            Err(BookmarkError::InvalidLocation)
        );
        assert_eq!(
            add(&mut list, "  ", ""),
            Err(BookmarkError::InvalidLocation)
        );
        assert_eq!(list.len(), 2);
        assert_eq!(add(&mut list, "/", ""), Ok(2));
        assert_eq!(list[2].location, "/");
    }

    #[test]
    fn rename_and_remove_by_index() {
        let mut list = vec![bookmark("/a", ""), bookmark("/b", "B")];
        rename(&mut list, 0, "  Alpha ").unwrap();
        rename(&mut list, 1, "").unwrap();
        assert_eq!(list, [bookmark("/a", "Alpha"), bookmark("/b", "")]);
        assert_eq!(
            rename(&mut list, 2, "x"),
            Err(BookmarkError::NoSuchBookmark)
        );
        assert_eq!(remove(&mut list, 0).unwrap(), bookmark("/a", "Alpha"));
        assert_eq!(list, [bookmark("/b", "")]);
        assert_eq!(remove(&mut list, 5), Err(BookmarkError::NoSuchBookmark));
    }

    #[test]
    fn reordering_stops_at_both_ends() {
        let mut list = vec![bookmark("/a", ""), bookmark("/b", ""), bookmark("/c", "")];
        assert_eq!(move_by(&mut list, 2, -1), Ok(1));
        assert_eq!(list[1].location, "/c");
        assert_eq!(move_by(&mut list, 0, -1), Ok(0));
        assert_eq!(move_by(&mut list, 2, 1), Ok(2));
        assert_eq!(move_by(&mut list, 0, 1), Ok(1));
        assert_eq!(
            list.iter().map(|b| b.location.as_str()).collect::<Vec<_>>(),
            ["/c", "/a", "/b"]
        );
        assert_eq!(move_by(&mut list, 3, 1), Err(BookmarkError::NoSuchBookmark));
    }

    #[test]
    fn names_fall_back_to_the_location() {
        assert_eq!(display_name(&bookmark("/srv/my data", "")), "my data");
        assert_eq!(display_name(&bookmark("/srv/x", " Label ")), "Label");
        assert_eq!(display_name(&bookmark("/", "")), "/");
        assert_eq!(display_name(&bookmark("sftp://host/a%20b/", "")), "a b");
        assert_eq!(display_name(&bookmark("sftp://host", "")), "host");
    }

    #[test]
    fn locations_map_both_ways() {
        assert_eq!(
            location_text(&Location::local("/tmp")).as_deref(),
            Some("/tmp")
        );
        assert_eq!(
            location_text(&Location::Remote {
                uri: "smb://s/x".to_owned()
            })
            .as_deref(),
            Some("smb://s/x")
        );
        assert_eq!(
            location_text(&Location::Virtual { id: "x".to_owned() }),
            None
        );
        assert_eq!(to_location("/tmp"), Some(Location::local("/tmp")));
        assert_eq!(
            to_location("file:///tmp/a%20b"),
            Some(Location::local("/tmp/a b"))
        );
        assert_eq!(
            to_location("sftp://h/p"),
            Some(Location::Remote {
                uri: "sftp://h/p".to_owned()
            })
        );
        assert_eq!(to_location("nope"), None);
        assert!(is_remote(&bookmark("sftp://h/p", "")));
        assert!(!is_remote(&bookmark("/p", "")));
    }

    #[test]
    fn markers_prefer_exact_then_the_deepest_container() {
        let places = [
            Some(Location::local("/")),
            Some(Location::local("/home/u")),
            Some(Location::local("/home/u/docs")),
            None,
            Some(Location::local("/home/u/docs/")),
            Some(Location::local("/home/u/other")),
        ];
        let at = |path: &str| place_markers(&places, &[Location::local(path)]);
        let exact = Some(PlaceMatch::Exact);
        let inside = |depth| Some(PlaceMatch::Inside(depth));
        // Equal locations win; a trailing slash does not matter.
        assert_eq!(at("/home/u/docs"), [None, None, exact, None, exact, None]);
        // Below a place: only the deepest containers, weakly.
        assert_eq!(
            at("/home/u/docs/a/b"),
            [None, None, inside(4), None, inside(4), None]
        );
        assert_eq!(at("/srv"), [inside(1), None, None, None, None, None]);
        // "/home/user" is not inside "/home/u".
        assert_eq!(at("/home/user")[1], None);
        // Nothing matches a location that is not local or remote.
        assert_eq!(
            place_markers(&places, &[Location::Virtual { id: "x".to_owned() }]),
            vec![None; 6]
        );
    }

    #[test]
    fn markers_compare_remote_uris_and_any_spelling() {
        let remote = |uri: &str| Location::Remote {
            uri: uri.to_owned(),
        };
        let places = [
            Some(remote("sftp://h/")),
            Some(remote("sftp://h/data/")),
            Some(Location::local("/real/home")),
        ];
        assert_eq!(
            place_markers(&places, &[remote("sftp://h/data")]),
            [None, Some(PlaceMatch::Exact), None]
        );
        assert_eq!(
            place_markers(&places, &[remote("sftp://h/data/x")])[1],
            Some(PlaceMatch::Inside(3))
        );
        assert_eq!(
            place_markers(&places, &[remote("sftp://hh/data")]),
            [None; 3]
        );
        // The second spelling (symlinks resolved) can match.
        assert_eq!(
            place_markers(
                &places,
                &[Location::local("/link/home"), Location::local("/real/home")]
            )[2],
            Some(PlaceMatch::Exact)
        );
    }

    #[test]
    fn panels_leave_a_vanished_mount() {
        let home = Path::new("/home/u");
        let exists = |path: &Path| {
            [
                "/",
                "/run",
                "/run/media",
                "/run/media/u",
                "/home/u",
                "/home/u/mnt",
            ]
            .iter()
            .any(|known| path == Path::new(known))
        };
        let usb = MountRoot::Local("/run/media/u/USB".into());
        let inside = Location::local("/run/media/u/USB/photos/2024");
        // The mount's container is no place to land: home.
        assert_eq!(
            fallback_after_unmount(&inside, &usb, home, exists),
            Some(Location::local("/home/u"))
        );
        // A mount below the home directory falls back to its parent folder.
        let own = MountRoot::Local("/home/u/mnt/disk".into());
        assert_eq!(
            fallback_after_unmount(&Location::local("/home/u/mnt/disk/x"), &own, home, exists),
            Some(Location::local("/home/u/mnt"))
        );
        // Not on the mount (a sibling with the same prefix included).
        for other in ["/run/media/u/USB2", "/home/u", "/run/media/u"] {
            assert_eq!(
                fallback_after_unmount(&Location::local(other), &usb, home, exists),
                None,
                "{other}"
            );
        }
        assert!(is_on_mount(&Location::local("/run/media/u/USB"), &usb));
        let archive = Location::Archive {
            container: Box::new(Location::local("/run/media/u/USB/a.zip")),
            inner: crate::location::ArchivePath("/".into()),
        };
        assert!(is_on_mount(&archive, &usb));
    }

    #[test]
    fn panels_leave_a_vanished_remote_mount() {
        let home = Path::new("/home/u");
        let share = MountRoot::Remote("smb://nas/share".to_owned());
        let remote = |uri: &str| Location::Remote {
            uri: uri.to_owned(),
        };
        for uri in ["smb://nas/share", "smb://nas/share/", "smb://nas/share/a/b"] {
            assert_eq!(
                fallback_after_unmount(&remote(uri), &share, home, |_| true),
                Some(Location::local("/home/u")),
                "{uri}"
            );
        }
        assert_eq!(
            fallback_after_unmount(&remote("smb://nas/share2/a"), &share, home, |_| true),
            None
        );
        assert_eq!(
            fallback_after_unmount(&Location::local("/x"), &share, home, |_| true),
            None
        );
    }
}
