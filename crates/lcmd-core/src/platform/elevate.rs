//! Opening local locations with administrator rights.
//!
//! lcmd never runs privileged code itself and never sees a password: a local
//! folder (or the archive or disk image file a location is inside of) is opened
//! again through the `GVfs` admin backend, as `admin:///<path>`, the same as
//! "Open as Administrator" in GNOME Files. `GVfs` asks for authentication
//! through polkit when the backend is mounted; file operations there go through
//! the remote file system (`GioVfs`) like any other `GVfs` location.
//!
//! This module only knows the shape of the locations. The URI of a path is
//! built by the caller (in the app: `lcmd_gio::admin`, with `GLib`'s URI
//! escaping), so names with spaces, `#`, `%` or newlines stay one path.

use std::path::{Path, PathBuf};

use crate::Location;

pub mod helper;

#[cfg(all(test, target_os = "linux"))]
#[path = "elevate_helper_failure_tests.rs"]
mod helper_failure_tests;

/// The URI scheme of the `GVfs` admin backend.
pub const ADMIN_SCHEME: &str = "admin";

/// Whether this process runs with administrator rights already (root): then
/// there is nothing to enter, and the window says so permanently. On Windows:
/// the process token is elevated (started with "Run as administrator"). It
/// cannot change during the process, so it is asked once.
#[must_use]
pub fn running_as_administrator() -> bool {
    #[cfg(unix)]
    {
        nix::unistd::geteuid().is_root()
    }
    #[cfg(windows)]
    {
        static ELEVATED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ELEVATED.get_or_init(crate::platform::process_is_elevated)
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

/// The location `location` is ultimately read from: itself, or for a member of
/// an archive the outermost container.
#[must_use]
pub fn root(location: &Location) -> &Location {
    let mut current = location;
    while let Location::Archive { container, .. } = current {
        current = container;
    }
    current
}

/// Whether `uri` is an `admin:` URI.
#[must_use]
pub fn is_admin_uri(uri: &str) -> bool {
    crate::vfs::uri_scheme(uri).is_some_and(|scheme| scheme == ADMIN_SCHEME)
}

/// Whether `location` is opened with administrator rights: an `admin:` location
/// or a member of an archive that is one.
#[must_use]
pub fn is_elevated(location: &Location) -> bool {
    matches!(root(location), Location::Remote { uri } if is_admin_uri(uri))
}

/// Whether `location` could be opened with administrator rights: a local
/// folder or file, or a member of an archive that is a local file.
#[must_use]
pub fn can_elevate(location: &Location) -> bool {
    matches!(root(location), Location::Local(path) if path.is_absolute())
}

/// `location` opened with administrator rights: a local path becomes the
/// `Remote` location of `admin_uri(path)`; inside an archive, the outermost
/// container does and the members stay the same. `None` for locations that
/// are not local, and when `admin_uri` cannot build a URI (`None` from it).
pub fn elevated(
    location: &Location,
    admin_uri: impl Fn(&Path) -> Option<String>,
) -> Option<Location> {
    match location {
        Location::Local(path) if path.is_absolute() => {
            let uri = admin_uri(path)?;
            is_admin_uri(&uri).then_some(Location::Remote { uri })
        }
        Location::Archive { container, inner } => Some(Location::Archive {
            container: Box::new(elevated(container, admin_uri)?),
            inner: inner.clone(),
        }),
        _ => None,
    }
}

/// The inverse of [`elevated`]: `location` opened with normal rights. An
/// `admin:` location becomes the `Local` path `admin_path` maps its URI to;
/// inside an archive, the outermost container does and the members stay the
/// same. `None` when `location` is not elevated or its URI cannot be mapped to
/// an absolute path (`None` from `admin_path`).
pub fn unelevated(
    location: &Location,
    admin_path: impl Fn(&str) -> Option<PathBuf>,
) -> Option<Location> {
    match location {
        Location::Remote { uri } if is_admin_uri(uri) => admin_path(uri)
            .filter(|path| path.is_absolute())
            .map(Location::Local),
        Location::Archive { container, inner } => Some(Location::Archive {
            container: Box::new(unelevated(container, admin_path)?),
            inner: inner.clone(),
        }),
        _ => None,
    }
}

// POSIX paths: `/root` is not absolute on Windows.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::location::ArchivePath;

    fn fake_path(uri: &str) -> Option<PathBuf> {
        let rest = uri.strip_prefix("admin://")?;
        Some(PathBuf::from(
            rest.replace("%20", " ")
                .replace("%23", "#")
                .replace("%25", "%"),
        ))
    }

    #[test]
    fn unelevating_is_the_inverse_of_elevating() {
        let fake = |path: &Path| {
            Some(format!(
                "admin://{}",
                path.to_string_lossy()
                    .replace('%', "%25")
                    .replace(' ', "%20")
                    .replace('#', "%23")
            ))
        };
        let plain = [
            Location::local("/"),
            Location::local("/root/a b"),
            Location::local("/srv/50% #off/x"),
            archive(Location::local("/srv/my disk.vdi"), "Partition 1/docs"),
            archive(
                archive(Location::local("/srv/d#1.vdi"), "p1/inner%20.zip"),
                "docs",
            ),
        ];
        for location in plain {
            let lifted = elevated(&location, fake).unwrap();
            assert!(is_elevated(&lifted));
            assert_eq!(unelevated(&lifted, fake_path), Some(location), "{lifted:?}");
        }
    }

    #[test]
    fn only_elevated_locations_can_be_unelevated() {
        assert_eq!(unelevated(&Location::local("/root"), fake_path), None);
        let remote = Location::Remote {
            uri: "sftp://host/root".into(),
        };
        assert_eq!(unelevated(&remote, fake_path), None);
        assert_eq!(unelevated(&archive(remote, "x"), fake_path), None);
        let admin = Location::Remote {
            uri: "admin:///root".into(),
        };
        assert_eq!(unelevated(&admin, |_| None), None);
        assert_eq!(unelevated(&archive(admin.clone(), "x"), |_| None), None);
        // A mapper that returns a relative path is not trusted.
        assert_eq!(unelevated(&admin, |_| Some(PathBuf::from("root"))), None);
    }

    #[allow(clippy::unnecessary_wraps)]
    fn fake_uri(path: &Path) -> Option<String> {
        Some(format!(
            "admin://{}",
            path.to_string_lossy().replace(' ', "%20")
        ))
    }

    fn archive(container: Location, inner: &str) -> Location {
        Location::Archive {
            container: Box::new(container),
            inner: ArchivePath(PathBuf::from(inner)),
        }
    }

    #[test]
    fn local_paths_become_admin_locations() {
        assert_eq!(
            elevated(&Location::local("/root/a b"), fake_uri),
            Some(Location::Remote {
                uri: "admin:///root/a%20b".into()
            })
        );
        assert_eq!(elevated(&Location::local("relative"), fake_uri), None);
    }

    #[test]
    fn archives_keep_their_members_and_elevate_the_outer_file() {
        let nested = archive(
            archive(Location::local("/srv/disk.vdi"), "p1/inner.zip"),
            "docs",
        );
        let lifted = elevated(&nested, fake_uri).unwrap();
        assert_eq!(
            lifted,
            archive(
                archive(
                    Location::Remote {
                        uri: "admin:///srv/disk.vdi".into()
                    },
                    "p1/inner.zip"
                ),
                "docs"
            )
        );
        assert!(is_elevated(&lifted));
        assert!(!can_elevate(&lifted));
        assert!(can_elevate(&nested));
        assert!(!is_elevated(&nested));
    }

    #[test]
    fn other_locations_cannot_be_elevated() {
        let remote = Location::Remote {
            uri: "sftp://host/root".into(),
        };
        assert_eq!(elevated(&remote, fake_uri), None);
        assert!(!can_elevate(&remote));
        assert!(!is_elevated(&remote));
        let virtual_location = Location::Virtual {
            id: "usage:".into(),
        };
        assert_eq!(elevated(&virtual_location, fake_uri), None);
        assert_eq!(elevated(&archive(remote, "x"), fake_uri), None);
    }

    #[test]
    fn a_mapper_without_an_admin_uri_elevates_nothing() {
        assert_eq!(elevated(&Location::local("/root"), |_| None), None);
        assert_eq!(
            elevated(&Location::local("/root"), |_| Some("file:///root".into())),
            None
        );
    }

    #[test]
    fn admin_uris_are_recognised_case_insensitively() {
        assert!(is_admin_uri("admin:///etc"));
        assert!(is_admin_uri("ADMIN:///etc"));
        assert!(!is_admin_uri("administrator:///etc"));
        assert!(!is_admin_uri("/admin/etc"));
    }
}
