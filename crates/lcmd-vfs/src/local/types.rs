//! What a file-system type changes compared with a plain POSIX file system, by
//! the name Linux gives it in `/proc/self/mountinfo`. [`super::mounts`] looks
//! the type up on Linux; [`super::volumes`] maps the names Windows gives its
//! volumes onto the same table.

use std::time::Duration;

use crate::info::{CaseSensitivity, FsTraits, HiddenModel, NameRules, PermissionModel};
use crate::vfs::VfsCaps;

/// What a file-system type changes compared with a plain POSIX file system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub traits: FsTraits,
    /// Capabilities the file system cannot provide.
    pub missing: VfsCaps,
    /// The medium or format cannot be written whatever the mount options say.
    pub read_only_format: bool,
}

/// What a file system without Unix permissions cannot change.
pub(super) const NO_MODES: VfsCaps = VfsCaps::PERMISSIONS.union(VfsCaps::OWNERSHIP);

/// FAT family: no permissions, owners or links; Windows name rules.
fn fat(case: CaseSensitivity, mtime: Duration, max_file_size: Option<u64>) -> Profile {
    Profile {
        traits: FsTraits {
            case,
            names: NameRules::windows(),
            hidden: HiddenModel::Both,
            permissions: PermissionModel::None,
            mtime_resolution: mtime,
            max_file_size,
            ..FsTraits::posix()
        },
        missing: NO_MODES.union(VfsCaps::SYMLINK).union(VfsCaps::HARDLINK),
        read_only_format: false,
    }
}

/// Traits for a file-system type as `mountinfo` names it (`None`: a POSIX one).
///
/// - `vfat`, `msdos`: case-insensitive, Windows names, 2 s times, files below 4 GiB.
///   (`msdos` has only 8.3 names; the stricter limit is not modelled.)
/// - `exfat`: case-insensitive-preserving, Windows names, 10 ms times.
/// - `ntfs`, `ntfs3`, `fuseblk` (ntfs-3g shows up as `fuseblk`, which other FUSE
///   block file systems share): the Linux drivers are case-sensitive by default
///   but the volume is shared with Windows, so Windows name rules apply; hidden is
///   attribute or dot; 100 ns times; links and POSIX permissions are emulated.
/// - `iso9660`, `squashfs`, `erofs`, `cramfs`: read-only by format.
/// - `udf`: writable, POSIX-like with microsecond times (`ro` still applies).
/// - `cifs`, `smb3`, `smbfs`: Windows names, case-insensitive-preserving. The
///   mode bits are made up from the `file_mode`/`dir_mode` options (typically
///   `0755` for everything), so there are no permissions unless `mounts::describe` finds
///   an option that keeps real ones.
/// - everything else (ext4, btrfs, xfs, nfs, `fuse.sshfs`, tmpfs, …): POSIX.
pub fn profile_for(fs_type: &str) -> Option<Profile> {
    let ms = Duration::from_millis;
    match fs_type {
        "vfat" | "fat" => Some(fat(
            CaseSensitivity::InsensitivePreserving,
            Duration::from_secs(2),
            Some(u64::from(u32::MAX)),
        )),
        "msdos" => Some(fat(
            CaseSensitivity::Insensitive,
            Duration::from_secs(2),
            Some(u64::from(u32::MAX)),
        )),
        "exfat" => Some(fat(CaseSensitivity::InsensitivePreserving, ms(10), None)),
        "ntfs" | "ntfs3" | "fuseblk" => Some(Profile {
            traits: FsTraits {
                names: NameRules::windows(),
                hidden: HiddenModel::Both,
                mtime_resolution: Duration::from_nanos(100),
                ..FsTraits::posix()
            },
            missing: VfsCaps::empty(),
            read_only_format: false,
        }),
        "iso9660" | "squashfs" | "erofs" | "cramfs" => Some(Profile {
            traits: FsTraits {
                mtime_resolution: Duration::from_secs(1),
                ..FsTraits::posix()
            },
            missing: VfsCaps::empty(),
            read_only_format: true,
        }),
        // Writable (USB sticks, DVD-RAM); only the `ro` option makes it read-only.
        // Case-sensitive, timestamps with microsecond resolution.
        "udf" => Some(Profile {
            traits: FsTraits {
                mtime_resolution: Duration::from_micros(1),
                ..FsTraits::posix()
            },
            missing: VfsCaps::empty(),
            read_only_format: false,
        }),
        "cifs" | "smb3" | "smbfs" => Some(Profile {
            traits: FsTraits {
                case: CaseSensitivity::InsensitivePreserving,
                names: NameRules::windows(),
                hidden: HiddenModel::Both,
                permissions: PermissionModel::None,
                mtime_resolution: Duration::from_nanos(100),
                ..FsTraits::posix()
            },
            missing: NO_MODES,
            read_only_format: false,
        }),
        _ => None,
    }
}
