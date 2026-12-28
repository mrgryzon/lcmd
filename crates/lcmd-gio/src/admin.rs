//! "Open as administrator": local locations opened again through the `GVfs`
//! admin backend (`admin:///<path>`), which asks for authentication through
//! polkit when it is mounted. lcmd never sees a password and never starts a
//! privileged program itself. See [`lcmd_core::elevate`].

use std::path::{Path, PathBuf};

use gio::prelude::*;
use lcmd_core::Location;
use lcmd_core::elevate::ADMIN_SCHEME;

/// The `admin:` URI of the absolute local path `path`, escaped by `GLib` like a
/// `file:` URI (spaces, `#`, `%`, newlines and bytes that are not UTF-8 are
/// percent-encoded), so any file name maps to exactly one path. `None` for a
/// relative path.
#[must_use]
pub fn admin_uri(path: &Path) -> Option<String> {
    if !path.is_absolute() {
        return None;
    }
    let uri = gio::File::for_path(path).uri();
    let rest = uri.strip_prefix("file://")?;
    // A `file:` URI of a local path has no host: `file:///…`.
    rest.starts_with('/')
        .then(|| format!("{ADMIN_SCHEME}://{rest}"))
}

/// The local path an `admin:` URI stands for (unescaped), if it is one.
#[must_use]
pub fn local_path(uri: &str) -> Option<PathBuf> {
    if !lcmd_core::elevate::is_admin_uri(uri) {
        return None;
    }
    let (_, rest) = uri.split_once(':')?;
    if !rest.starts_with("///") {
        return None;
    }
    crate::file_for_uri(&format!("file:{rest}")).path()
}

/// `location` opened with normal rights again: the inverse of [`elevated`]
/// ([`lcmd_core::elevate::unelevated`] with [`local_path`]).
#[must_use]
pub fn unelevated(location: &Location) -> Option<Location> {
    lcmd_core::elevate::unelevated(location, local_path)
}

/// `location` opened with administrator rights ([`lcmd_core::elevate::elevated`]
/// with [`admin_uri`]).
#[must_use]
pub fn elevated(location: &Location) -> Option<Location> {
    lcmd_core::elevate::elevated(location, admin_uri)
}

/// Whether locations can be opened as administrator here: GIO knows the admin
/// scheme (`GVfs` with its admin backend is installed), and lcmd is neither
/// sandboxed (Flatpak: the backend would run outside the sandbox's view of the
/// files) nor on Windows. Pure, for tests: `schemes` are GIO's supported URI
/// schemes.
#[must_use]
pub fn available_with<S: AsRef<str>>(schemes: &[S], sandboxed: bool, windows: bool) -> bool {
    !sandboxed
        && !windows
        && schemes
            .iter()
            .any(|scheme| scheme.as_ref().eq_ignore_ascii_case(ADMIN_SCHEME))
}

/// [`available_with`] for this process.
#[must_use]
pub fn available() -> bool {
    use lcmd_core::PlatformServices;
    available_with(
        &crate::supported_uri_schemes(),
        crate::GioPlatform.capabilities().flatpak_sandbox,
        cfg!(windows),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn paths_become_escaped_admin_uris_and_back() {
        for (path, uri) in [
            ("/", "admin:///"),
            ("/root", "admin:///root"),
            ("/srv/a b/c#d%e", "admin:///srv/a%20b/c%23d%25e"),
            ("/tmp/line\nbreak?x=1", "admin:///tmp/line%0Abreak%3Fx=1"),
        ] {
            assert_eq!(admin_uri(Path::new(path)).as_deref(), Some(uri), "{path:?}");
            assert_eq!(local_path(uri).as_deref(), Some(Path::new(path)), "{uri}");
        }
        assert_eq!(admin_uri(Path::new("relative/path")), None);
    }

    #[cfg(unix)]
    #[test]
    fn names_that_are_not_utf8_keep_their_bytes() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let path = Path::new(OsStr::from_bytes(b"/data/caf\xe9"));
        let uri = admin_uri(path).unwrap();
        assert_eq!(uri, "admin:///data/caf%E9");
        assert_eq!(local_path(&uri).as_deref(), Some(path));
    }

    #[test]
    fn only_admin_uris_have_a_local_path() {
        assert_eq!(local_path("file:///etc"), None);
        assert_eq!(local_path("sftp://host/etc"), None);
        assert_eq!(local_path("admin://host/etc"), None);
    }

    #[cfg(unix)]
    #[test]
    fn locations_and_archives_are_elevated() {
        let image = Location::Archive {
            container: Box::new(Location::local("/root/my disk.vdi")),
            inner: lcmd_core::location::ArchivePath(PathBuf::from("Partition 1")),
        };
        assert_eq!(
            elevated(&image),
            Some(Location::Archive {
                container: Box::new(Location::Remote {
                    uri: "admin:///root/my%20disk.vdi".into()
                }),
                inner: lcmd_core::location::ArchivePath(PathBuf::from("Partition 1")),
            })
        );
    }

    #[cfg(unix)]
    #[test]
    fn elevated_locations_are_unelevated_with_unescaped_names() {
        use lcmd_core::location::ArchivePath;
        for location in [
            Location::local("/srv/a b/c#d%e"),
            Location::Archive {
                container: Box::new(Location::local("/root/my disk#1.vdi")),
                inner: ArchivePath(PathBuf::from("Partition 1/50%")),
            },
        ] {
            let lifted = elevated(&location).unwrap();
            assert_eq!(unelevated(&lifted), Some(location));
        }
        assert_eq!(unelevated(&Location::local("/etc")), None);
    }

    #[test]
    fn availability_needs_the_scheme_and_no_sandbox() {
        let with = ["file", "sftp", "admin"];
        let without = ["file", "sftp"];
        assert!(available_with(&with, false, false));
        assert!(available_with(&["ADMIN"], false, false));
        assert!(!available_with(&without, false, false));
        assert!(!available_with(&with, true, false));
        assert!(!available_with(&with, false, true));
    }
}
