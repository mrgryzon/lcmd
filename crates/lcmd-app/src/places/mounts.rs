//! Which mounts the Places menu lists, and under which heading.
//!
//! GIO's `g_unix_mount_guess_should_display` is not bound by the vendored
//! gtk-rs, so the same idea is applied to `/proc/self/mountinfo` here: only
//! block-device mounts outside the system directories are "Devices", and only
//! mounts of remote filesystems are "Network". Everything else (`/dev`, `/sys`,
//! `/proc`, `/run`, cgroups, tmpfs, overlay, snap loops, the EFI partition,
//! btrfs subvolumes of `/`) is hidden. `/` and the home directory already have
//! fixed rows ("Root", "Home") and are not repeated.

// Windows lists drives instead of mounts; the mount logic is Linux-only there.
#![cfg_attr(windows, allow(dead_code))]

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use lcmd_core::{Volume, VolumeKind};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountEntry {
    pub mount_point: PathBuf,
    pub fs_type: String,
    pub source: OsString,
    /// Volume label from GIO, preferred over the mount point's name.
    pub label: Option<String>,
    /// Chooses the icon; only Windows drives are told apart.
    pub kind: VolumeKind,
    /// `false` for a Windows network drive that did not answer.
    pub available: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountClass {
    /// Local block devices: internal partitions, USB drives, card readers.
    Device,
    /// Remote filesystems mounted through the kernel or FUSE.
    Network,
}

const NETWORK_FILESYSTEMS: &[&str] = &[
    "nfs",
    "nfs4",
    "cifs",
    "smb3",
    "smbfs",
    "sshfs",
    "fuse.sshfs",
    "davfs",
    "fuse.davfs2",
    "fuse.curlftpfs",
    "fuse.rclone",
    "fuse.s3fs",
    "fuse.gcsfuse",
    "afs",
    "ceph",
    "glusterfs",
    "fuse.glusterfs",
    "lustre",
    "ncpfs",
    "9p",
];

/// Filesystems that never back a user-visible drive, even on a block device.
const HIDDEN_FILESYSTEMS: &[&str] = &["squashfs", "erofs", "swap", "autofs", "overlay", "ramfs"];

/// Mount points under these directories are system plumbing; `/run/media`,
/// `/media`, `/mnt` and the home directory are the exceptions.
const SYSTEM_PREFIXES: &[&str] = &[
    "/dev", "/proc", "/sys", "/run", "/boot", "/efi", "/var", "/usr", "/etc", "/opt", "/srv",
    "/root", "/tmp", "/snap", "/home",
];

fn is_block_device(source: &OsString) -> bool {
    let source = source.to_string_lossy();
    let Some(name) = source.strip_prefix("/dev/") else {
        return false;
    };
    // Loop devices carry snaps and image mounts; RAM disks are scratch space.
    !(name.starts_with("loop") || name.starts_with("ram") || name.starts_with("zram"))
}

/// The Places section for one mount, or `None` if it is not listed.
#[must_use]
pub fn classify(entry: &MountEntry, home: &Path) -> Option<MountClass> {
    let mount = entry.mount_point.as_path();
    if mount == Path::new("/") || mount == home || !mount.is_absolute() {
        return None;
    }
    let fs_type = entry.fs_type.as_str();
    // GIO's own mounts of remote locations come from the volume monitor.
    if mount.starts_with("/run/user") && mount.components().any(|c| c.as_os_str() == "gvfs") {
        return None;
    }
    if NETWORK_FILESYSTEMS.contains(&fs_type) {
        return Some(MountClass::Network);
    }
    if HIDDEN_FILESYSTEMS.contains(&fs_type) || !is_block_device(&entry.source) {
        return None;
    }
    let user_mount = mount.starts_with("/run/media")
        || mount.starts_with("/media")
        || mount.starts_with("/mnt")
        || (mount.starts_with(home) && home != Path::new("/"));
    let system = SYSTEM_PREFIXES
        .iter()
        .any(|prefix| mount.starts_with(prefix));
    (user_mount || !system).then_some(MountClass::Device)
}

/// Whether a mount only exists to build a Flatpak sandbox: the application's own
/// files (`/app`), the app's data directory and the files bound into it, and the
/// plain `/media` and `/run/media` directories the permissions of the manifest
/// expose. Real drives are mounted below those (`/run/media/<user>/<label>`).
#[must_use]
pub fn is_sandbox_plumbing(mount: &Path, home: &Path) -> bool {
    mount == Path::new("/app")
        || mount == Path::new("/media")
        || mount == Path::new("/run/media")
        || mount.starts_with(home.join(".var/app"))
        || mount.starts_with("/run/host")
        || mount.starts_with("/run/flatpak")
}

/// The listed mounts, one per mount point, in mount order.
#[must_use]
pub fn places_mounts(entries: &[MountEntry], home: &Path) -> Vec<(MountClass, MountEntry)> {
    let mut result: Vec<(MountClass, MountEntry)> = Vec::new();
    for entry in entries {
        if let Some(class) = classify(entry, home) {
            // A later mount on the same point hides the earlier one.
            result.retain(|(_, seen)| seen.mount_point != entry.mount_point);
            result.push((class, entry.clone()));
        }
    }
    result
}

#[cfg(test)]
thread_local! {
    /// Replaces `/proc/self/mountinfo` in GUI tests (they cannot mount drives).
    pub static TEST_MOUNTINFO: std::cell::RefCell<Option<Vec<u8>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(target_os = "linux")]
#[must_use]
pub fn read_mounts() -> Vec<MountEntry> {
    #[cfg(test)]
    let fake = TEST_MOUNTINFO.with(|fake| fake.borrow().clone());
    #[cfg(not(test))]
    let fake: Option<Vec<u8>> = None;
    let Some(data) = fake.or_else(|| std::fs::read("/proc/self/mountinfo").ok()) else {
        return Vec::new();
    };
    lcmd_core::platform::basic_unix::parse_mountinfo(&data)
        .unwrap_or_default()
        .into_iter()
        .map(|mount| MountEntry {
            mount_point: mount.mount_point,
            fs_type: mount.filesystem,
            source: mount.source,
            label: None,
            kind: VolumeKind::default(),
            available: true,
        })
        .collect()
}

#[cfg(not(target_os = "linux"))]
#[must_use]
pub fn read_mounts() -> Vec<MountEntry> {
    Vec::new()
}

/// Windows lists drive letters instead of mounts: local and removable drives
/// are "Devices", mapped network drives "Network". The label is the drive's
/// display name (`System (C:)`).
#[must_use]
#[cfg_attr(not(windows), allow(dead_code))]
pub fn drive_places(volumes: &[Volume]) -> Vec<(MountClass, MountEntry)> {
    volumes
        .iter()
        .filter_map(|volume| {
            let lcmd_core::Location::Local(mount_point) = &volume.location else {
                return None;
            };
            let class = if volume.kind == VolumeKind::Network {
                MountClass::Network
            } else {
                MountClass::Device
            };
            Some((
                class,
                MountEntry {
                    mount_point: mount_point.clone(),
                    fs_type: volume.filesystem.clone().unwrap_or_default(),
                    source: OsString::new(),
                    label: Some(volume.name.clone()),
                    kind: volume.kind,
                    available: volume.available,
                },
            ))
        })
        .collect()
}

/// The symbolic icon of a Places row for a mount.
#[must_use]
pub fn icon_name(class: MountClass, kind: VolumeKind) -> &'static str {
    match (class, kind) {
        (MountClass::Network, _) | (_, VolumeKind::Network) => "folder-remote-symbolic",
        (_, VolumeKind::Removable) => "drive-removable-media-symbolic",
        (_, VolumeKind::Optical) => "media-optical-symbolic",
        (_, VolumeKind::Fixed) => "drive-harddisk-symbolic",
    }
}

/// A local mount GIO's volume monitor reports (user-visible by GIO's own rules).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GioMount {
    pub mount_point: PathBuf,
    pub name: String,
}

/// Adds GIO's mounts to the mountinfo list, deduplicated by mount point: a
/// GIO mount takes over the label of a listed one and is added as a device if
/// mountinfo filtering hid it (zfs pools, fuse drives without a `/dev` source).
#[must_use]
pub fn merge_gio_mounts(
    mut listed: Vec<(MountClass, MountEntry)>,
    gio: &[GioMount],
    home: &Path,
) -> Vec<(MountClass, MountEntry)> {
    for mount in gio {
        let path = mount.mount_point.as_path();
        if !path.is_absolute()
            || path == Path::new("/")
            || path == home
            || path.components().any(|c| c.as_os_str() == "gvfs")
        {
            continue;
        }
        if let Some((_, existing)) = listed.iter_mut().find(|(_, e)| e.mount_point == path) {
            if !mount.name.is_empty() {
                existing.label = Some(mount.name.clone());
            }
        } else {
            listed.push((
                MountClass::Device,
                MountEntry {
                    mount_point: mount.mount_point.clone(),
                    fs_type: String::new(),
                    source: OsString::new(),
                    label: (!mount.name.is_empty()).then(|| mount.name.clone()),
                    kind: VolumeKind::default(),
                    available: true,
                },
            ));
        }
    }
    listed
}

/// What GIO knows about a volume that has no mount.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VolumeFacts {
    pub can_mount: bool,
    pub should_automount: bool,
    /// Its drive is removable (USB stick, card reader) or its media is (disc).
    pub removable: bool,
}

/// Whether Places lists an unmounted volume: what the desktop would mount for
/// the user (`should_automount`) and removable drives and media, so that
/// internal partitions the desktop keeps out of sight stay out of the list.
#[must_use]
pub fn lists_unmounted_volume(facts: VolumeFacts) -> bool {
    facts.can_mount && (facts.should_automount || facts.removable)
}

/// Whether a volume that has just appeared is mounted at once: the setting is
/// on and the desktop would mount it (`should_automount`).
#[must_use]
pub fn automount_wanted(enabled: bool, facts: VolumeFacts) -> bool {
    enabled && facts.can_mount && facts.should_automount
}

/// The volumes lcmd has already tried to mount on insertion, so that each
/// insertion is handled once (several windows listen to the same monitor, and
/// GIO announces a volume again when its media changes). A volume the user
/// unmounts afterwards is not mounted again: only its removal (unplugging)
/// makes it new.
#[derive(Debug, Default)]
pub struct AutomountLog {
    seen: std::collections::HashSet<String>,
}

impl AutomountLog {
    /// Records `key` as handled; true when it was new.
    pub fn first_time(&mut self, key: &str) -> bool {
        self.seen.insert(key.to_owned())
    }

    /// The volume went away: the next insertion is new.
    pub fn forget(&mut self, key: &str) {
        self.seen.remove(key);
    }
}

/// What GIO says a mount and its drive can do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MountFacts {
    pub can_unmount: bool,
    /// The mount, its volume's drive or the drive can eject, or (a USB stick)
    /// stop, which is what "Safely remove" does.
    pub can_eject: bool,
}

/// The buttons of a mounted drive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DriveActions {
    pub unmount: bool,
    pub eject: bool,
}

/// Unmount and Eject are offered when GIO can do them, never for system
/// mounts (`/`, `/home`, `/boot`, ...).
#[must_use]
pub fn drive_actions(facts: MountFacts, system: bool) -> DriveActions {
    DriveActions {
        unmount: facts.can_unmount && !system,
        eject: facts.can_eject && !system,
    }
}

/// Whether the mount at `mount_point` is a system mount: one in the kernel's
/// list that [`classify`] hides from Places. Mounts the kernel list does not
/// show (`GVfs` shares) are not system mounts.
#[must_use]
pub fn is_system_mount(mount_point: &Path, entries: &[MountEntry], home: &Path) -> bool {
    entries
        .iter()
        .rev()
        .find(|entry| entry.mount_point == mount_point)
        .is_some_and(|entry| classify(entry, home).is_none())
}

/// Row title: the volume label, else the mount point's last component (the
/// full path is the subtitle).
#[must_use]
pub fn display_name(entry: &MountEntry) -> String {
    if let Some(label) = &entry.label {
        return label.clone();
    }
    entry.mount_point.file_name().map_or_else(
        || entry.mount_point.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(mount: &str, fs: &str, source: &str) -> MountEntry {
        MountEntry {
            mount_point: mount.into(),
            fs_type: fs.into(),
            source: source.into(),
            label: None,
            kind: VolumeKind::default(),
            available: true,
        }
    }

    fn class(mount: &str, fs: &str, source: &str) -> Option<MountClass> {
        classify(&entry(mount, fs, source), Path::new("/home/user"))
    }

    #[cfg(unix)]
    #[test]
    fn local_drives_are_devices() {
        for (mount, fs, source) in [
            ("/run/media/user/USB", "vfat", "/dev/sdb1"),
            ("/media/user/Backup", "ext4", "/dev/sdc1"),
            ("/mnt/data", "btrfs", "/dev/dm-2"),
            ("/data", "xfs", "/dev/nvme0n1p3"),
            ("/home/user/Games", "ext4", "/dev/sda2"),
            ("/run/media/user/Win", "fuse.ntfs-3g", "/dev/sdd1"),
        ] {
            assert_eq!(
                class(mount, fs, source),
                Some(MountClass::Device),
                "{mount}"
            );
        }
    }

    #[test]
    fn flatpak_sandbox_mounts_are_recognised() {
        let home = Path::new("/home/user");
        for mount in [
            "/app",
            "/media",
            "/run/media",
            "/home/user/.var/app/org.example.App",
            "/home/user/.var/app/org.example.App/config/user-dirs.dirs",
            "/run/host/fonts",
        ] {
            assert!(is_sandbox_plumbing(Path::new(mount), home), "{mount}");
        }
        for mount in [
            "/run/media/user/USB",
            "/media/user/Backup",
            "/mnt/data",
            "/data",
        ] {
            assert!(!is_sandbox_plumbing(Path::new(mount), home), "{mount}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn remote_filesystems_are_network() {
        for (mount, fs, source) in [
            ("/home/user/nas/share", "cifs", "//nas/share"),
            ("/mnt/nfs", "nfs4", "server:/export"),
            ("/home/user/sshfs", "fuse.sshfs", "user@host:/"),
            ("/mnt/dav", "fuse.davfs2", "https://example.org/dav"),
        ] {
            assert_eq!(
                class(mount, fs, source),
                Some(MountClass::Network),
                "{mount}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn pseudo_and_system_mounts_are_hidden() {
        for (mount, fs, source) in [
            ("/", "ext4", "/dev/sda1"),
            ("/dev", "devtmpfs", "devtmpfs"),
            ("/dev/pts", "devpts", "devpts"),
            ("/dev/shm", "tmpfs", "tmpfs"),
            ("/sys", "sysfs", "sysfs"),
            ("/sys/fs/cgroup", "cgroup2", "cgroup2"),
            ("/proc", "proc", "proc"),
            ("/proc/sys/fs/binfmt_misc", "autofs", "systemd-1"),
            ("/run", "tmpfs", "tmpfs"),
            ("/run/user/1000", "tmpfs", "tmpfs"),
            ("/run/user/1000/gvfs", "fuse.gvfsd-fuse", "gvfsd-fuse"),
            ("/run/user/1000/doc", "fuse.portal", "portal"),
            ("/tmp", "tmpfs", "tmpfs"),
            ("/boot", "vfat", "/dev/nvme0n1p1"),
            ("/boot/efi", "vfat", "/dev/nvme0n1p1"),
            ("/var/log", "btrfs", "/dev/dm-1"),
            ("/srv", "btrfs", "/dev/dm-1"),
            ("/home", "btrfs", "/dev/dm-1"),
            ("/snap/core/1", "squashfs", "/dev/loop3"),
            ("/mnt/image", "iso9660", "/dev/loop5"),
            ("/mnt/zram", "ext4", "/dev/zram0"),
            ("/overlay", "overlay", "overlay"),
            ("/data", "ext4", "tmpfs"),
            ("/run/docker/netns/default", "nsfs", "nsfs"),
            ("/home/user", "ext4", "/dev/sda3"),
        ] {
            assert_eq!(class(mount, fs, source), None, "{mount}");
        }
        assert_eq!(class("relative", "ext4", "/dev/sda1"), None);
    }

    #[cfg(unix)]
    #[test]
    fn mount_list_keeps_order_and_the_last_mount_per_point() {
        let entries = [
            entry("/", "btrfs", "/dev/dm-1"),
            entry("/dev", "devtmpfs", "devtmpfs"),
            entry("/mnt/a", "ext4", "/dev/sda1"),
            entry("/home/user/Nas", "cifs", "//nas/a"),
            entry("/mnt/a", "ext4", "/dev/sdb1"),
        ];
        let listed = places_mounts(&entries, Path::new("/home/user"));
        assert_eq!(
            listed
                .iter()
                .map(|(class, e)| (*class, e.source.to_str().unwrap()))
                .collect::<Vec<_>>(),
            [
                (MountClass::Network, "//nas/a"),
                (MountClass::Device, "/dev/sdb1")
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn gio_mounts_merge_by_mount_point() {
        let home = Path::new("/home/user");
        let listed = places_mounts(
            &[
                entry("/run/media/user/USB", "vfat", "/dev/sdb1"),
                entry("/zpool/data", "zfs", "zpool/data"),
            ],
            home,
        );
        assert_eq!(listed.len(), 1);
        let gio = |path: &str, name: &str| GioMount {
            mount_point: path.into(),
            name: name.into(),
        };
        let merged = merge_gio_mounts(
            listed,
            &[
                gio("/run/media/user/USB", "Camera card"),
                gio("/zpool/data", "data"),
                gio("/", "root"),
                gio("/home/user", "home"),
                gio("/run/user/1000/gvfs/x", "gvfs"),
                gio("/zpool/data", "data"),
            ],
            home,
        );
        let names = merged
            .iter()
            .map(|(_, e)| display_name(e))
            .collect::<Vec<_>>();
        assert_eq!(names, ["Camera card", "data"]);
        assert!(merged.iter().all(|(class, _)| *class == MountClass::Device));
        assert_eq!(merged[0].1.fs_type, "vfat");
    }

    #[test]
    fn names_use_the_last_path_component() {
        assert_eq!(
            display_name(&entry("/run/media/u/My USB", "vfat", "/dev/sdb1")),
            "My USB"
        );
        assert_eq!(display_name(&entry("/", "ext4", "/dev/sda1")), "/");
    }

    #[test]
    fn windows_drives_become_devices_and_network_places() {
        let volume = |letter: &str, name: &str, kind: VolumeKind| Volume {
            location: lcmd_core::Location::local(format!("{letter}:\\")),
            name: name.to_owned(),
            filesystem: Some("NTFS".to_owned()),
            kind,
            available: true,
        };
        let drives = drive_places(&[
            volume("C", "System (C:)", VolumeKind::Fixed),
            volume("E", "CAMERA (E:)", VolumeKind::Removable),
            volume("Z", "media on nas (Z:)", VolumeKind::Network),
            Volume {
                location: lcmd_core::Location::Remote {
                    uri: "smb://x/y".into(),
                },
                name: "ignored".into(),
                filesystem: None,
                kind: VolumeKind::Fixed,
                available: true,
            },
        ]);
        let summary = drives
            .iter()
            .map(|(class, entry)| (*class, display_name(entry), icon_name(*class, entry.kind)))
            .collect::<Vec<_>>();
        assert_eq!(
            summary,
            [
                (
                    MountClass::Device,
                    "System (C:)".to_owned(),
                    "drive-harddisk-symbolic"
                ),
                (
                    MountClass::Device,
                    "CAMERA (E:)".to_owned(),
                    "drive-removable-media-symbolic"
                ),
                (
                    MountClass::Network,
                    "media on nas (Z:)".to_owned(),
                    "folder-remote-symbolic"
                ),
            ]
        );
        assert_eq!(
            icon_name(MountClass::Device, VolumeKind::Optical),
            "media-optical-symbolic"
        );
        // Linux mounts keep the icons they always had.
        assert_eq!(
            icon_name(MountClass::Device, VolumeKind::default()),
            "drive-harddisk-symbolic"
        );
        assert_eq!(
            icon_name(MountClass::Network, VolumeKind::default()),
            "folder-remote-symbolic"
        );
    }

    #[test]
    fn this_machines_mounts_are_filtered_without_pseudo_entries() {
        for (_, entry) in places_mounts(&read_mounts(), Path::new("/home/nobody")) {
            let mount = entry.mount_point.to_string_lossy();
            assert!(
                !["/dev", "/proc", "/sys"]
                    .iter()
                    .any(|p| mount.starts_with(p)),
                "{mount}"
            );
        }
    }

    #[test]
    fn unmounted_volumes_are_listed_when_the_desktop_would_mount_them() {
        let facts = |can_mount, should_automount, removable| VolumeFacts {
            can_mount,
            should_automount,
            removable,
        };
        assert!(lists_unmounted_volume(facts(true, true, false)));
        assert!(lists_unmounted_volume(facts(true, false, true)));
        // Internal partitions the desktop does not mount, and volumes that
        // cannot be mounted (an unformatted disc), stay out.
        assert!(!lists_unmounted_volume(facts(true, false, false)));
        assert!(!lists_unmounted_volume(facts(false, true, true)));
    }

    /// What GIO reports for typical drives: (name, facts, listed, automounted).
    /// The first four are the facts captured from real udisks2/GVfs on Debian
    /// (GNOME and KDE VMs, a USB stick with the kernel's removable flag on and
    /// off, with and without a partition table, exFAT, locked LUKS): the drive
    /// is removable, the volume can be mounted and `should_automount` is true.
    fn typical_volumes() -> Vec<(&'static str, VolumeFacts, bool, bool)> {
        let facts = |should_automount, removable| VolumeFacts {
            can_mount: true,
            should_automount,
            removable,
        };
        vec![
            ("USB stick", facts(true, true), true, true),
            (
                "USB stick, partitioned, exFAT",
                facts(true, true),
                true,
                true,
            ),
            // Locked LUKS volume on a stick: mounting asks for the passphrase.
            ("LUKS stick", facts(true, true), true, true),
            // A stick the user already unmounted once: GVfs clears
            // `should_automount`; the drive is still removable.
            ("unmounted by the user", facts(false, true), true, false),
            ("SD card in a reader", facts(true, true), true, true),
            // Optical drive: the disc is removable, nothing mounts it by itself.
            ("optical disc", facts(false, true), true, false),
            // An internal partition the desktop keeps out of sight.
            ("internal partition", facts(false, false), false, false),
            (
                "unformatted disc",
                VolumeFacts {
                    can_mount: false,
                    ..facts(true, true)
                },
                false,
                false,
            ),
        ]
    }

    #[test]
    fn typical_drives_are_listed_or_hidden_as_a_file_manager_does() {
        for (name, facts, listed, _) in typical_volumes() {
            assert_eq!(lists_unmounted_volume(facts), listed, "{name}");
        }
    }

    #[test]
    fn only_volumes_the_desktop_would_mount_are_mounted_on_insertion() {
        for (name, facts, _, automounted) in typical_volumes() {
            assert_eq!(automount_wanted(true, facts), automounted, "{name}");
            assert!(!automount_wanted(false, facts), "{name}: setting off");
        }
    }

    #[test]
    fn an_insertion_is_handled_once_until_the_volume_is_removed() {
        let mut log = AutomountLog::default();
        assert!(log.first_time("uuid-1"));
        // Another window, or the user unmounting and GIO announcing it again.
        assert!(!log.first_time("uuid-1"));
        assert!(log.first_time("uuid-2"));
        log.forget("uuid-1");
        assert!(log.first_time("uuid-1"), "plugged in again");
    }

    #[test]
    fn drive_buttons_follow_what_gio_can_do_and_never_touch_system_mounts() {
        let facts = |can_unmount, can_eject| MountFacts {
            can_unmount,
            can_eject,
        };
        let actions = |unmount, eject| DriveActions { unmount, eject };
        assert_eq!(drive_actions(facts(true, true), false), actions(true, true));
        assert_eq!(
            drive_actions(facts(true, false), false),
            actions(true, false)
        );
        assert_eq!(
            drive_actions(facts(false, true), false),
            actions(false, true)
        );
        assert_eq!(
            drive_actions(facts(false, false), false),
            actions(false, false)
        );
        assert_eq!(
            drive_actions(facts(true, true), true),
            actions(false, false)
        );
    }

    #[cfg(unix)]
    #[test]
    fn system_mounts_are_found_in_the_kernel_list() {
        let home = Path::new("/home/user");
        let entries = [
            entry("/", "ext4", "/dev/sda2"),
            entry("/boot", "ext4", "/dev/sda1"),
            entry("/home/user", "ext4", "/dev/sda3"),
            entry("/run/media/user/USB", "vfat", "/dev/sdb1"),
            entry("/mnt/nas", "cifs", "//nas/share"),
        ];
        for mount in ["/", "/boot", "/home/user"] {
            assert!(is_system_mount(Path::new(mount), &entries, home), "{mount}");
        }
        for mount in ["/run/media/user/USB", "/mnt/nas", "/run/user/1000/gvfs/x"] {
            assert!(
                !is_system_mount(Path::new(mount), &entries, home),
                "{mount}"
            );
        }
    }
}
