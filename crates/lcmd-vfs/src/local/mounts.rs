//! Per-mount description of local paths on Linux.
//!
//! `/proc/self/mountinfo` lists every mount with its file-system type, per-mount
//! options and super-block options. [`parse_mountinfo`] turns the text into
//! [`Mount`]s, [`find_mount`] picks the one containing a path (the longest
//! mount-point prefix, compared by components; for stacked mounts on the same
//! point the later line, the topmost mount, wins) and [`profile_for`] maps the
//! file-system type to what differs from a POSIX file system.
//!
//! The kernel lists mount points as the process sees them, so a path is first
//! resolved with `canonicalize` (symlinks followed: a directory reached through a
//! link lives on the link target's mount) and, when that fails (the path does not
//! exist), made absolute lexically with `std::path::absolute`. The parsed table is
//! cached for [`CACHE_TTL`]; `info` runs per navigation, not per entry. Mount
//! points that are not valid UTF-8 are matched lossily.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::types::NO_MODES;
pub use super::types::{Profile, profile_for};
use crate::info::{FsTraits, PermissionModel, ReadOnlyReason};
use crate::vfs::VfsCaps;

/// How long a parsed mount table is reused.
pub const CACHE_TTL: Duration = Duration::from_secs(2);

/// One line of `/proc/self/mountinfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub point: PathBuf,
    pub fs_type: String,
    /// The per-mount or the super-block options contain `ro`.
    pub read_only: bool,
    /// The mount source (`/dev/sda1`, `//server/share`, `tmpfs`).
    pub source: String,
    /// The device number as `major:minor`.
    pub device: String,
    /// The super-block options (`rw,vers=3.1.1,file_mode=0755,…`).
    pub options: String,
}

/// Decodes the kernel's `\ooo` octal escapes (space is `\040`, tab `\011`, newline
/// `\012`, backslash `\134`, and `#` is `\043` for some fields of newer
/// kernels). Anything else is kept as is.
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\'
            && index + 3 < bytes.len()
            && bytes[index + 1..=index + 3]
                .iter()
                .all(|byte| (b'0'..=b'7').contains(byte))
        {
            let value = u32::from(bytes[index + 1] - b'0') * 64
                + u32::from(bytes[index + 2] - b'0') * 8
                + u32::from(bytes[index + 3] - b'0');
            if let Ok(byte) = u8::try_from(value) {
                out.push(byte);
                index += 4;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn has_ro(options: &str) -> bool {
    options.split(',').any(|option| option == "ro")
}

/// Parses `/proc/self/mountinfo` text; malformed lines are skipped.
///
/// Line: `id parent major:minor root mount-point options [optional…] - fstype source super-options`.
pub fn parse_mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            // One space ends a field: an empty mount source leaves two next to
            // each other, and a name may hold other white space (U+3000).
            let fields: Vec<&str> = line.split(' ').collect();
            let dash = fields.iter().skip(6).position(|field| *field == "-")? + 6;
            let point = unescape(fields.get(4)?);
            let options = fields.get(5)?;
            let fs_type = (*fields.get(dash + 1)?).to_owned();
            let source = fields
                .get(dash + 2)
                .map_or_else(String::new, |s| unescape(s));
            let super_options = fields.get(dash + 3).copied().unwrap_or("");
            Some(Mount {
                point: PathBuf::from(point),
                fs_type,
                read_only: has_ro(options) || has_ro(super_options),
                source,
                device: (*fields.get(2)?).to_owned(),
                options: super_options.to_owned(),
            })
        })
        .collect()
}

/// The mount containing `path` (absolute): the longest mount point that is a
/// prefix by components. Later lines win ties (stacked mounts).
pub fn find_mount<'a>(mounts: &'a [Mount], path: &Path) -> Option<&'a Mount> {
    let mut best: Option<&Mount> = None;
    for mount in mounts {
        if path.starts_with(&mount.point)
            && best.is_none_or(|current| {
                mount.point.components().count() >= current.point.components().count()
            })
        {
            best = Some(mount);
        }
    }
    best
}

const MUTATING: VfsCaps = VfsCaps::WRITE
    .union(VfsCaps::CREATE_DIR)
    .union(VfsCaps::REMOVE)
    .union(VfsCaps::RENAME)
    .union(VfsCaps::MOVE)
    .union(VfsCaps::SYMLINK)
    .union(VfsCaps::HARDLINK)
    .union(VfsCaps::PERMISSIONS)
    .union(VfsCaps::OWNERSHIP)
    .union(VfsCaps::SET_TIMES)
    .union(VfsCaps::TRASH);

/// The result of looking a path up: traits, capabilities to drop and read-only reason.
#[derive(Clone, Debug)]
pub struct Description {
    pub mount: Mount,
    pub fs_type: String,
    pub traits: FsTraits,
    pub missing: VfsCaps,
    pub read_only: Option<ReadOnlyReason>,
}

/// SMB mount options under which the mode bits are real: the Unix (`unix`) or
/// SMB 3.1.1 POSIX (`posix`) extensions, or modes kept in the ACL (`cifsacl`,
/// `modefromsid`).
const SMB_REAL_MODE_OPTIONS: [&str; 4] = ["unix", "posix", "cifsacl", "modefromsid"];

/// Combines a mount with the profile of its type.
pub fn describe(mount: &Mount) -> Description {
    let profile = profile_for(&mount.fs_type);
    let (mut traits, mut missing, format) = profile.map_or_else(
        || (FsTraits::posix(), VfsCaps::empty(), false),
        |profile| (profile.traits, profile.missing, profile.read_only_format),
    );
    if matches!(mount.fs_type.as_str(), "cifs" | "smb3" | "smbfs")
        && mount
            .options
            .split(',')
            .any(|option| SMB_REAL_MODE_OPTIONS.contains(&option))
    {
        traits.permissions = PermissionModel::Posix;
        missing.remove(NO_MODES);
    }
    let read_only = if format {
        Some(ReadOnlyReason::Format)
    } else if mount.read_only {
        Some(ReadOnlyReason::Mount)
    } else {
        None
    };
    if read_only.is_some() {
        missing |= MUTATING;
    }
    Description {
        mount: mount.clone(),
        fs_type: mount.fs_type.clone(),
        traits,
        missing,
        read_only,
    }
}

type Table = Arc<Vec<Mount>>;

static CACHE: Mutex<Option<(Instant, Table)>> = Mutex::new(None);

fn table() -> Option<Table> {
    let mut cache = CACHE.lock().ok()?;
    if let Some((read_at, table)) = cache.as_ref()
        && read_at.elapsed() < CACHE_TTL
    {
        return Some(Arc::clone(table));
    }
    let text = std::fs::read("/proc/self/mountinfo").ok()?;
    let table = Arc::new(parse_mountinfo(&String::from_utf8_lossy(&text)));
    *cache = Some((Instant::now(), Arc::clone(&table)));
    Some(table)
}

/// The type of the single mount `GVfs` exposes its locations under
/// (`/run/user/<uid>/gvfs/<location>/…`).
const GVFS_FUSE: &str = "fuse.gvfsd-fuse";

/// `GVfs` locations (the folder names below the `GVfs` FUSE mount) whose mode bits
/// are made up: Windows and Apple shares, `WebDAV`, FTP, cameras and phones,
/// cloud drives.
const GVFS_WITHOUT_MODES: [&str; 11] = [
    "smb-share:",
    "smb-server:",
    "afp-volume:",
    "dav:",
    "davs:",
    "ftp:",
    "ftps:",
    "mtp:",
    "gphoto2:",
    "google-drive:",
    "onedrive:",
];

/// Describes the mount containing `path` (absolute, resolved), with what the
/// location below a `GVfs` FUSE mount changes.
fn describe_path(mount: &Mount, path: &Path) -> Description {
    let mut description = describe(mount);
    if mount.fs_type == GVFS_FUSE
        && let Ok(below) = path.strip_prefix(&mount.point)
        && let Some(first) = below.components().next()
    {
        let name = first.as_os_str().to_string_lossy();
        if GVFS_WITHOUT_MODES
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            description.traits.permissions = PermissionModel::None;
            description.missing |= NO_MODES;
        }
    }
    description
}

/// Describes the mount containing `path`; `None` when the table is unavailable
/// (no `/proc`) or no mount matches.
pub fn lookup(path: &Path) -> Option<Description> {
    let resolved = std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .ok()?;
    let table = table()?;
    find_mount(&table, &resolved).map(|mount| describe_path(mount, &resolved))
}

/// Whether an entry called `name` may be described otherwise than its folder: a
/// mount point (of that name, wherever it is: comparing the whole path would
/// need the folder resolved), or a location of the `GVfs` mount.
fn may_differ(mounts: &[Mount], name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    let name = name.as_ref();
    GVFS_WITHOUT_MODES
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || mounts
            .iter()
            .any(|mount| mount.point.file_name() == Some(OsStr::new(name)))
}

/// Whether [`lookup`] of `path` gives what it gives for its folder. Asks only
/// whether `path` is a link.
pub fn on_mount_of_folder(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        table().is_some_and(|table| !may_differ(&table, name)) && super::leads_nowhere_else(path)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::info::{CaseSensitivity, NameRules};

    const SAMPLE: &str = "\
22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw,errors=remount-ro
30 22 0:26 / /run rw,nosuid shared:5 - tmpfs tmpfs rw,mode=755
41 22 259:3 / /boot/efi rw,relatime shared:9 - vfat /dev/nvme0n1p1 rw,fmask=0077
50 22 8:17 / /media/me/USB\\040STICK rw,nosuid shared:20 - exfat /dev/sdb1 rw,uid=1000
51 22 8:33 / /mnt/win rw,relatime shared:21 - fuseblk /dev/sdc1 rw,user_id=0
52 22 11:0 / /media/me/DISC ro,nosuid shared:22 - iso9660 /dev/sr0 ro
53 22 0:50 / /mnt/share rw,relatime shared:23 - cifs //srv/share rw,vers=3.1.1
54 22 259:2 /home/me/data /srv/bind ro,relatime shared:1 - ext4 /dev/nvme0n1p2 rw,errors=remount-ro
55 22 8:1 / /mnt/superro rw,relatime - ext4 /dev/sda1 ro,errors=remount-ro
56 22 0:60 / /mnt/back\\134slash rw - ext4 /dev/sda2 rw
garbage line
57 22 8:2 / /mnt/win/inner rw - ext4 /dev/sda3 rw
58 22 8:3 / /mnt/win/inner rw - btrfs /dev/sda4 rw
";

    fn mounts() -> Vec<Mount> {
        parse_mountinfo(SAMPLE)
    }

    fn at<'a>(mounts: &'a [Mount], path: &str) -> &'a Mount {
        find_mount(mounts, Path::new(path)).expect("mount")
    }

    #[test]
    fn parses_fields_and_skips_garbage() {
        let mounts = mounts();
        assert_eq!(mounts.len(), 12);
        assert_eq!(mounts[0].point, Path::new("/"));
        assert_eq!(mounts[0].fs_type, "ext4");
        assert!(!mounts[0].read_only);
        assert_eq!(mounts[0].source, "/dev/nvme0n1p2");
        assert_eq!(mounts[0].device, "259:2");
        assert_eq!(mounts[6].source, "//srv/share");
        assert_eq!(parse_mountinfo("").len(), 0);
    }

    #[test]
    fn mount_points_and_gvfs_locations_may_differ_from_their_folder() {
        let mounts = mounts();
        for name in [
            "run",
            "efi",
            "USB STICK",
            "inner",
            "smb-share:server=s,share=x",
        ] {
            assert!(may_differ(&mounts, OsStr::new(name)), "{name}");
        }
        for name in ["a.txt", "boot", "media", "USB", "sftp:host=h"] {
            assert!(!may_differ(&mounts, OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn octal_escapes_are_decoded() {
        let mounts = mounts();
        assert_eq!(
            at(&mounts, "/media/me/USB STICK/x/y").point,
            Path::new("/media/me/USB STICK")
        );
        assert_eq!(
            at(&mounts, "/mnt/back\\slash/f").point,
            Path::new("/mnt/back\\slash")
        );
        assert_eq!(unescape("a\\040b\\011c\\12"), "a b\tc\\12");
    }

    #[test]
    fn only_a_space_ends_a_field() {
        let mounts = parse_mountinfo("1 0 0:1 / /mnt/a\u{3000}\\043b rw - ext4  ro\n");
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts[0].point, Path::new("/mnt/a\u{3000}#b"));
        assert_eq!(mounts[0].source, "");
        assert_eq!(mounts[0].options, "ro");
        assert!(mounts[0].read_only);
    }

    #[test]
    fn longest_prefix_by_components_and_topmost_wins() {
        let mounts = mounts();
        assert_eq!(at(&mounts, "/home/me").fs_type, "ext4");
        assert_eq!(at(&mounts, "/boot/efi/EFI").fs_type, "vfat");
        // `/boot/efi2` is not below `/boot/efi`.
        assert_eq!(at(&mounts, "/boot/efi2").point, Path::new("/"));
        assert_eq!(at(&mounts, "/mnt/win/doc").fs_type, "fuseblk");
        // Two mounts on the same point: the later line is on top.
        assert_eq!(at(&mounts, "/mnt/win/inner/a").fs_type, "btrfs");
        assert_eq!(at(&mounts, "/mnt/win").point, Path::new("/mnt/win"));
    }

    #[test]
    fn read_only_from_mount_or_super_options_and_bind_mounts() {
        let mounts = mounts();
        assert!(at(&mounts, "/media/me/DISC/a").read_only);
        // Bind mount of a rw file system, mounted ro per mount.
        let bind = at(&mounts, "/srv/bind/x");
        assert_eq!(bind.fs_type, "ext4");
        assert!(bind.read_only);
        // Per-mount rw, super-block ro.
        assert!(at(&mounts, "/mnt/superro").read_only);
        assert!(!at(&mounts, "/run/user").read_only);
        // `errors=remount-ro` is not `ro`.
        assert!(!at(&mounts, "/").read_only);
    }

    #[test]
    fn describe_applies_read_only_and_type_traits() {
        let mounts = mounts();
        let disc = describe(at(&mounts, "/media/me/DISC"));
        assert_eq!(disc.read_only, Some(ReadOnlyReason::Format));
        assert!(disc.missing.contains(VfsCaps::WRITE | VfsCaps::TRASH));
        assert!(!disc.missing.contains(VfsCaps::READ));

        let bind = describe(at(&mounts, "/srv/bind"));
        assert_eq!(bind.read_only, Some(ReadOnlyReason::Mount));
        assert_eq!(bind.traits, FsTraits::posix());
        assert!(bind.missing.contains(MUTATING));

        let root = describe(at(&mounts, "/"));
        assert_eq!(root.read_only, None);
        assert_eq!(root.missing, VfsCaps::empty());
    }

    #[test]
    fn ro_option_on_writable_types_is_a_mount_reason() {
        for fs_type in ["ext4", "udf", "vfat"] {
            let mut mount = Mount {
                point: PathBuf::from("/mnt/x"),
                fs_type: fs_type.to_owned(),
                read_only: false,
                source: String::new(),
                device: "0:1".to_owned(),
                options: String::new(),
            };
            let writable = describe(&mount);
            assert_eq!(writable.read_only, None, "{fs_type}");
            assert!(!writable.missing.contains(VfsCaps::WRITE), "{fs_type}");
            mount.read_only = true;
            let ro = describe(&mount);
            assert_eq!(ro.read_only, Some(ReadOnlyReason::Mount), "{fs_type}");
            assert!(ro.missing.contains(MUTATING), "{fs_type}");
        }
        let text =
            "1 0 0:1 / /mnt/u ro - udf /dev/sdb1 rw\n2 0 0:2 / /mnt/w rw - udf /dev/sdb2 rw\n";
        let mounts = parse_mountinfo(text);
        assert_eq!(describe(&mounts[0]).read_only, Some(ReadOnlyReason::Mount));
        assert_eq!(describe(&mounts[1]).read_only, None);
    }

    #[test]
    fn type_table() {
        let profile_of = |name: &str| profile_for(name).expect(name);
        for fs in [
            "ext4",
            "btrfs",
            "xfs",
            "nfs",
            "nfs4",
            "fuse.sshfs",
            "tmpfs",
            "",
        ] {
            assert_eq!(profile_for(fs), None, "{fs}");
        }
        let vfat = profile_of("vfat");
        assert_eq!(vfat.traits.case, CaseSensitivity::InsensitivePreserving);
        assert_eq!(vfat.traits.names, NameRules::windows());
        assert_eq!(vfat.traits.mtime_resolution, Duration::from_secs(2));
        assert_eq!(vfat.traits.max_file_size, Some(4 * 1024 * 1024 * 1024 - 1));
        assert_eq!(vfat.traits.permissions, PermissionModel::None);
        assert!(vfat.missing.contains(VfsCaps::SYMLINK | VfsCaps::HARDLINK));
        assert_eq!(
            profile_of("msdos").traits.case,
            CaseSensitivity::Insensitive
        );

        let exfat = profile_of("exfat");
        assert_eq!(exfat.traits.mtime_resolution, Duration::from_millis(10));
        assert_eq!(exfat.traits.max_file_size, None);
        assert_eq!(exfat.traits.case, CaseSensitivity::InsensitivePreserving);

        for ntfs in ["ntfs", "ntfs3", "fuseblk"] {
            let profile = profile_of(ntfs);
            assert_eq!(profile.traits.case, CaseSensitivity::Sensitive);
            assert_eq!(profile.traits.names, NameRules::windows());
            assert_eq!(profile.missing, VfsCaps::empty());
        }
        assert!(!profile_of("udf").read_only_format);
        for media in ["iso9660", "squashfs", "erofs"] {
            assert!(profile_of(media).read_only_format, "{media}");
        }
        for smb in ["cifs", "smb3"] {
            let profile = profile_of(smb);
            assert_eq!(profile.traits.case, CaseSensitivity::InsensitivePreserving);
            assert_eq!(profile.traits.names, NameRules::windows());
            assert_eq!(profile.traits.permissions, PermissionModel::None);
            assert!(profile.missing.contains(NO_MODES));
        }
    }

    #[test]
    fn smb_mounts_have_permissions_only_with_real_modes() {
        let text = "\
1 0 0:1 / /mnt/plain rw - cifs //srv/a rw,vers=3.1.1,nounix,file_mode=0755,dir_mode=0755
2 0 0:2 / /mnt/unix rw - cifs //srv/b rw,vers=1.0,unix,file_mode=0755
3 0 0:3 / /mnt/posix rw - smb3 //srv/c rw,vers=3.1.1,posix
4 0 0:4 / /mnt/acl rw - cifs //srv/d rw,cifsacl
5 0 0:5 / /mnt/sid rw - cifs //srv/e rw,modefromsid
6 0 0:6 / /mnt/nounix rw - cifs //srv/f rw,nounix,noposix
";
        let mounts = parse_mountinfo(text);
        for (index, posix) in [false, true, true, true, true, false]
            .into_iter()
            .enumerate()
        {
            let description = describe(&mounts[index]);
            let expected = if posix {
                PermissionModel::Posix
            } else {
                PermissionModel::None
            };
            assert_eq!(description.traits.permissions, expected, "{index}");
            assert_eq!(description.missing.contains(NO_MODES), !posix, "{index}");
            assert_eq!(description.traits.names, NameRules::windows(), "{index}");
        }
        // Other types never look at the SMB options.
        let ext4 = parse_mountinfo("1 0 0:1 / /x rw - ext4 /dev/sda1 rw,unix\n");
        assert_eq!(
            describe(&ext4[0]).traits.permissions,
            PermissionModel::Posix
        );
        let vfat = parse_mountinfo("1 0 0:1 / /x rw - vfat /dev/sda1 rw,posix\n");
        assert_eq!(describe(&vfat[0]).traits.permissions, PermissionModel::None);
    }

    #[test]
    fn gvfs_fuse_locations_without_modes() {
        let text = "1 0 0:1 / /run/user/1000/gvfs rw,nosuid - fuse.gvfsd-fuse gvfsd-fuse rw\n";
        let mounts = parse_mountinfo(text);
        let model = |path: &str| {
            let path = Path::new(path);
            describe_path(find_mount(&mounts, path).expect("mount"), path)
                .traits
                .permissions
        };
        for path in [
            "/run/user/1000/gvfs/smb-share:server=nas,share=data/doc.txt",
            "/run/user/1000/gvfs/smb-share:server=nas,share=data",
            "/run/user/1000/gvfs/dav:host=example.org,ssl=false/a",
            "/run/user/1000/gvfs/mtp:host=Phone/Internal",
        ] {
            assert_eq!(model(path), PermissionModel::None, "{path}");
        }
        for path in [
            "/run/user/1000/gvfs/sftp:host=example.org/home",
            "/run/user/1000/gvfs/nfs:host=nas,prefix=%2Fexport/a",
            "/run/user/1000/gvfs",
        ] {
            assert_eq!(model(path), PermissionModel::Posix, "{path}");
        }
        assert!(
            describe_path(
                &mounts[0],
                Path::new("/run/user/1000/gvfs/smb-share:server=nas,share=data")
            )
            .missing
            .contains(NO_MODES)
        );
    }

    #[test]
    fn lookup_of_a_real_path_finds_a_mount() {
        // Needs /proc; the root mount always exists there.
        if Path::new("/proc/self/mountinfo").exists() {
            let description = lookup(Path::new("/")).expect("root mount");
            assert_ne!(description.fs_type, "");
        }
        // A path that does not exist still resolves lexically.
        assert!(
            lookup(Path::new("/definitely/not/there")).is_some() || !Path::new("/proc").exists()
        );
    }
}
