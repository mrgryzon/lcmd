//! What the local file system is and can do: its capabilities, traits and
//! properties, on Linux the mount a path is on (read-only mounts, FAT, exFAT,
//! NTFS, ISO and CIFS traits) and on Windows the FAT and exFAT volumes. `lcmd-core`'s `LocalVfs` reads and changes the
//! files; this describes them, so that the archive code can ask whether an
//! archive file may be changed.

use std::borrow::Cow;
use std::sync::{Arc, LazyLock};

use crate::info::{FsInfo, FsKind, FsTraits};
use crate::location::Location;
use crate::n_;
use crate::property::{self, PropertyDescriptor, keys};
use crate::vfs::VfsCaps;

#[cfg(target_os = "linux")]
pub mod mounts;
pub mod types;
pub mod volumes;

/// The platform default; [`local_info`] refines it for the volume or mount of
/// one path.
pub fn local_traits() -> FsTraits {
    #[cfg(windows)]
    {
        FsTraits::windows()
    }
    #[cfg(not(windows))]
    {
        FsTraits::posix()
    }
}

/// Extra properties `LocalVfs` entries carry (see [`extra_properties`]).
pub fn local_properties() -> Arc<[PropertyDescriptor]> {
    static PROPERTIES: LazyLock<Arc<[PropertyDescriptor]>> = LazyLock::new(|| {
        property::standard_subset(&[
            keys::ACCESSED,
            #[cfg(unix)]
            keys::UNIX_ALLOCATED,
            #[cfg(unix)]
            keys::UNIX_CTIME,
            #[cfg(unix)]
            keys::UNIX_DEV,
            #[cfg(unix)]
            keys::UNIX_INODE,
            #[cfg(unix)]
            keys::UNIX_NLINK,
        ])
    });
    PROPERTIES.clone()
}

/// The capabilities of the local file system, before a mount narrows them.
pub fn local_capabilities() -> VfsCaps {
    let common = VfsCaps::READ
        | VfsCaps::WRITE
        | VfsCaps::CREATE_DIR
        | VfsCaps::REMOVE
        | VfsCaps::RENAME
        | VfsCaps::MOVE
        | VfsCaps::SYMLINK
        | VfsCaps::HARDLINK
        | VfsCaps::WATCH
        | VfsCaps::PERMISSIONS
        | VfsCaps::SET_TIMES
        | VfsCaps::SEEK
        | VfsCaps::LOCAL_PATH;
    // Same platforms as `Capabilities::trash` (`BasicPlatform::trash`).
    let trash = if cfg!(any(target_os = "linux", windows)) {
        VfsCaps::TRASH
    } else {
        VfsCaps::empty()
    };
    let platform = if cfg!(windows) {
        VfsCaps::SET_ATTRIBUTES
    } else if cfg!(unix) {
        VfsCaps::OWNERSHIP
    } else {
        VfsCaps::empty()
    };
    common | trash | platform
}

/// The platform description; on Linux refined by the mount containing the path
/// (`mounts`: read-only mounts, FAT, exFAT, NTFS, ISO, CIFS traits), on Windows
/// by the file system of the path's volume (`volumes`: FAT, exFAT; network
/// places keep the default). Elsewhere (and when `/proc` is unavailable or the
/// volume does not answer) the platform default.
pub fn local_info(location: &Location) -> FsInfo {
    #[allow(unused_mut)]
    let mut info = FsInfo {
        kind: FsKind::LOCAL,
        label: Cow::Borrowed(n_!("Local file system")),
        caps: local_capabilities(),
        traits: local_traits(),
        properties: local_properties(),
        read_only: None,
    };
    #[cfg(target_os = "linux")]
    if let Location::Local(path) = location
        && let Some(mount) = mounts::lookup(path)
    {
        info.label = Cow::Owned(format!("Local file system ({})", mount.fs_type));
        info.traits = mount.traits;
        info.caps.remove(mount.missing);
        info.read_only = mount.read_only;
    }
    #[cfg(windows)]
    if let Location::Local(path) = location
        && let Some(name) = volumes::file_system_name(path)
    {
        volumes::apply(&mut info, &name);
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    let _ = location;
    info
}

/// Whether [`local_info`] of `location` is that of the folder it is in, without
/// asking the volume; see [`Vfs::described_by_folder`](crate::vfs::Vfs::described_by_folder).
pub fn described_by_folder(location: &Location) -> bool {
    let Location::Local(path) = location else {
        return false;
    };
    // `..` has no name (its folder is not the one before it), and a lone name
    // no folder.
    if path.file_name().is_none()
        || path
            .parent()
            .is_none_or(|parent| parent.as_os_str().is_empty())
    {
        return false;
    }
    #[cfg(target_os = "linux")]
    return mounts::on_mount_of_folder(path);
    #[cfg(windows)]
    return volumes::on_volume_of_folder(path);
    #[cfg(not(any(target_os = "linux", windows)))]
    true
}

/// Whether `path` exists and is not a link (nor, on Windows, a junction or a
/// folder a volume is mounted in): it is where its folder is.
#[cfg(any(target_os = "linux", windows))]
fn leads_nowhere_else(path: &std::path::Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| !metadata.file_type().is_symlink())
}
