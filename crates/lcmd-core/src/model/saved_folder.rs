//! Where a start goes when the folder a saved tab showed is gone: the nearest
//! folder above it that exists. A folder that is only out of reach (a drive or
//! share that is not mounted, a server, a mount that answers with an error)
//! is not gone: the tab keeps it.
//!
//! [`nearest_existing`] reads the file system and can block for as long as a
//! disk or share does not answer: call it on a thread of its own.

use std::io;
use std::path::{Path, PathBuf};

use crate::Location;

/// Folders drives and shares are mounted below. Unmounting removes the mount
/// point (or leaves it empty), so a path below one of these is gone only when
/// something is mounted on the way to what is left of it.
const MOUNT_PARENTS: [&str; 4] = ["/media", "/run/media", "/mnt", "/Volumes"];

/// What is mounted now, and what the system can mount.
#[derive(Clone, Debug, Default)]
pub struct Mounts {
    /// Mount points with their file system type.
    pub mounted: Vec<(PathBuf, String)>,
    /// Mount points of `/etc/fstab`.
    pub configured: Vec<PathBuf>,
}

impl Mounts {
    /// Reads `/proc/self/mountinfo` and `/etc/fstab`; empty where there are
    /// none (Windows: a drive or share that is away has no folder above it
    /// that exists).
    #[must_use]
    pub fn read() -> Self {
        #[cfg(target_os = "linux")]
        {
            let mounted = std::fs::read("/proc/self/mountinfo")
                .map(|data| crate::platform::basic_unix::parse_mountinfo(&data))
                .map(|mounts| {
                    mounts
                        .into_iter()
                        .map(|mount| (mount.mount_point, mount.filesystem))
                        .collect()
                })
                .unwrap_or_default();
            let configured = std::fs::read("/etc/fstab")
                .map(|text| fstab_mount_points(&text))
                .unwrap_or_default();
            Self {
                mounted,
                configured,
            }
        }
        #[cfg(not(target_os = "linux"))]
        Self::default()
    }

    /// Whether `gone`, of which `left` still exists, may only be unreachable.
    fn may_be_unmounted(&self, gone: &Path, left: &Path) -> bool {
        let is_mounted = |path: &Path| self.mounted.iter().any(|(mount, _)| mount == path);
        if self
            .configured
            .iter()
            .any(|point| point.parent().is_some() && gone.starts_with(point) && !is_mounted(point))
        {
            return true;
        }
        // An automount point that did not mount.
        let deepest = self
            .mounted
            .iter()
            .filter(|(mount, _)| left.starts_with(mount))
            .max_by_key(|(mount, _)| mount.components().count());
        if deepest.is_some_and(|(_, kind)| kind == "autofs") {
            return true;
        }
        // Below the folder of GVfs's mounts, the share is a folder of one
        // mount: it is there only while something is left below that folder.
        let gvfs = gone
            .ancestors()
            .find(|folder| folder.starts_with("/run/user") && folder.ends_with("gvfs"));
        if let Some(gvfs) = gvfs {
            return left == gvfs || !left.starts_with(gvfs);
        }
        MOUNT_PARENTS.iter().any(|parent| {
            gone.starts_with(parent)
                && !self.mounted.iter().any(|(mount, _)| {
                    mount != Path::new(parent)
                        && mount.starts_with(parent)
                        && left.starts_with(mount)
                })
        })
    }
}

/// By bytes: a line that is not UTF-8 does not cost the others.
#[cfg(target_os = "linux")]
fn fstab_mount_points(text: &[u8]) -> Vec<PathBuf> {
    text.split(|byte| *byte == b'\n')
        .filter(|line| !line.trim_ascii_start().starts_with(b"#"))
        .filter_map(|line| {
            line.split(u8::is_ascii_whitespace)
                .filter(|field| !field.is_empty())
                .nth(1)
        })
        .filter(|point| point.starts_with(b"/"))
        .map(|point| crate::platform::basic_unix::unescape(point).into())
        .collect()
}

/// Whether there is nothing at `path`, as opposed to not being able to tell.
fn is_missing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// The folder a tab saved at `location` is to show instead, if `location` is a
/// local folder that is gone, or lies in an archive whose local file is gone.
/// `None` when it is there, may be there, or is not a local place.
#[must_use]
pub fn nearest_existing(location: &Location, mounts: &Mounts) -> Option<Location> {
    let mut place = location;
    let mut archive = false;
    while let Location::Archive { container, .. } = place {
        place = container;
        archive = true;
    }
    let Location::Local(path) = place else {
        return None;
    };
    match std::fs::metadata(path) {
        // The archive's file is there, or the folder is.
        Ok(data) if archive || data.is_dir() => return None,
        Ok(_) => {}
        Err(error) if is_missing(&error) => {}
        Err(_) => return None,
    }
    for folder in path.ancestors().skip(1) {
        if folder.as_os_str().is_empty() {
            break;
        }
        match std::fs::metadata(folder) {
            Ok(data) if data.is_dir() => {
                return (!mounts.may_be_unmounted(path, folder)).then(|| Location::local(folder));
            }
            Ok(_) => {}
            Err(error) if is_missing(&error) => {}
            Err(_) => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::location::ArchivePath;

    fn archive(file: &Path) -> Location {
        Location::Archive {
            container: Box::new(Location::local(file)),
            inner: ArchivePath(PathBuf::from("inner")),
        }
    }

    #[test]
    fn a_gone_folder_or_archive_gives_the_nearest_folder_above() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let kept = root.join("kept");
        std::fs::create_dir(&kept).unwrap();
        std::fs::write(kept.join("file"), "x").unwrap();
        let mounts = Mounts::default();
        let found = |location: &Location| nearest_existing(location, &mounts);
        let kept_location = Some(Location::local(&kept));
        assert_eq!(found(&Location::local(kept.join("a/b/c"))), kept_location);
        // A file took the folder's place.
        assert_eq!(found(&Location::local(kept.join("file"))), kept_location);
        assert_eq!(
            found(&Location::local(kept.join("file/below"))),
            kept_location
        );
        assert_eq!(found(&archive(&kept.join("gone.zip"))), kept_location);
        assert_eq!(found(&archive(&kept.join("away/gone.zip"))), kept_location);
        assert_eq!(found(&Location::local(&kept)), None);
        assert_eq!(found(&archive(&kept.join("file"))), None);
        assert_eq!(
            found(&Location::Remote {
                uri: "sftp://host/gone".into()
            }),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_looked_into_is_kept() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let locked = root.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root may look anywhere.
        if std::fs::metadata(locked.join("x")).is_err_and(|error| !is_missing(&error)) {
            let location = Location::local(locked.join("x"));
            assert_eq!(nearest_existing(&location, &Mounts::default()), None);
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn every_line_of_fstab_gives_its_mount_point() {
        let points = fstab_mount_points(
            b"# caf\xe9 /nowhere\nUUID=1 /mnt/a\\043b\\134c ext4 rw 0 1\n\n//h/s /mnt/caf\xc3\xa9 cifs rw\n",
        );
        assert_eq!(points, [Path::new("/mnt/a#b\\c"), Path::new("/mnt/café")]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn drives_and_shares_that_are_not_mounted_are_not_gone() {
        let mounts = |mounted: &[(&str, &str)]| {
            Mounts {
            mounted: mounted
                .iter()
                .map(|(point, kind)| (PathBuf::from(point), (*kind).to_owned()))
                .collect(),
            configured: fstab_mount_points(
                b"# comment /nowhere\nUUID=1 / ext4 rw 0 1\nnas:/x /home/u/my\\040nas nfs noauto 0 0\n",
            ),
        }
        };
        let root = [("/", "ext4")];
        let away = |mounted: &[(&str, &str)], gone: &str, left: &str| {
            mounts(mounted).may_be_unmounted(Path::new(gone), Path::new(left))
        };
        assert!(!away(&root, "/home/u/gone", "/home/u"));
        // A drive: its mount point goes with it.
        assert!(away(&root, "/run/media/u/USB/photos", "/run/media/u"));
        assert!(away(&root, "/media/USB", "/media"));
        assert!(away(&root, "/mnt/disk/a", "/mnt/disk"));
        let usb = [
            ("/", "ext4"),
            ("/run", "tmpfs"),
            ("/run/media/u/USB", "vfat"),
        ];
        assert!(!away(&usb, "/run/media/u/USB/photos", "/run/media/u/USB"));
        assert!(away(&usb, "/run/media/u/OTHER/photos", "/run/media/u"));
        // Listed in fstab and not mounted.
        assert!(away(&root, "/home/u/my nas/docs", "/home/u/my nas"));
        let nas = [("/", "ext4"), ("/home/u/my nas", "nfs4")];
        assert!(!away(&nas, "/home/u/my nas/docs", "/home/u/my nas"));
        let auto = [("/", "ext4"), ("/net", "autofs")];
        assert!(away(&auto, "/net/host/share", "/net"));
        // GVfs: one mount for all shares.
        let gvfs = [("/", "ext4"), ("/run/user/1000/gvfs", "fuse.gvfsd-fuse")];
        let share = "/run/user/1000/gvfs/smb-share:server=a,share=b";
        assert!(away(&gvfs, &format!("{share}/dir"), "/run/user/1000/gvfs"));
        assert!(!away(&gvfs, &format!("{share}/dir"), share));
    }
}
