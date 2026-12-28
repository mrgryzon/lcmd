//! The file system of the volume a local path is on, on Windows.
//!
//! Only FAT, FAT32 and exFAT differ from the platform default (NTFS): no links
//! and no permissions, coarser times and, on FAT, files below 4 GiB. Which of
//! them it is, and what that changes, comes from the table Linux uses
//! ([`super::types::profile_for`]).
//!
//! `GetVolumeInformationW` asks the device, so it runs on a probe thread
//! ([`crate::probe`]) that the caller waits for only briefly: an empty card
//! reader or a sleeping disk cannot hold up the main thread. Network drives and
//! UNC paths are not asked at all.

use std::borrow::Cow;

use crate::info::{FsInfo, FsTraits};

use super::types::profile_for;

/// The type, as the table names it, for a file-system name Windows reports
/// (`None`: the platform default).
fn table_type(name: &str) -> Option<&'static str> {
    if name.eq_ignore_ascii_case("FAT") || name.eq_ignore_ascii_case("FAT32") {
        Some("vfat")
    } else if name.eq_ignore_ascii_case("exFAT") {
        Some("exfat")
    } else {
        None
    }
}

/// Narrows `info`, the description of a Windows volume, by the name of the
/// volume's file system. How paths are written, what is hidden and which
/// attributes exist belong to Windows and stay.
pub fn apply(info: &mut FsInfo, name: &str) {
    let Some(fs_type) = table_type(name) else {
        return;
    };
    let Some(profile) = profile_for(fs_type) else {
        return;
    };
    info.label = Cow::Owned(format!("Local file system ({fs_type})"));
    info.traits = FsTraits {
        path_style: info.traits.path_style,
        hidden: info.traits.hidden,
        permissions: info.traits.permissions,
        ..profile.traits
    };
    info.caps.remove(profile.missing);
}

#[cfg(windows)]
pub use lookup::{file_system_name, on_volume_of_folder};

#[cfg(windows)]
mod lookup {
    use std::path::{Component, Path, PathBuf, Prefix};
    use std::sync::LazyLock;
    use std::time::Duration;

    use winsafe::co;

    use crate::probe::ProbeCache;

    /// How long an answer is reused, like the Linux mount table.
    const FRESH: Duration = Duration::from_secs(2);
    /// How long the caller waits for a volume to answer.
    const WAIT: Duration = Duration::from_millis(500);

    static PROBES: LazyLock<ProbeCache<PathBuf, Option<String>>> =
        LazyLock::new(|| ProbeCache::new(FRESH));

    /// The name of the file system (`NTFS`, `FAT32`, `exFAT`) of the volume
    /// holding `path`; `None` for network places and when the volume does not
    /// answer (in time).
    pub fn file_system_name(path: &Path) -> Option<String> {
        if is_network(path) {
            return None;
        }
        let owned = path.to_path_buf();
        PROBES
            .get(&path.to_path_buf(), WAIT, move || probe(&owned))
            .flatten()
    }

    /// Whether [`file_system_name`] of `path` is that of its folder. A mounted
    /// volume is a reparse point of the same kind as a junction. Nothing is asked
    /// about a network place, as `file_system_name` asks nothing there.
    pub fn on_volume_of_folder(path: &Path) -> bool {
        is_network(path) || crate::local::leads_nowhere_else(path)
    }

    /// A UNC path or a path on a mapped network drive. Does not contact the
    /// server.
    fn is_network(path: &Path) -> bool {
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return false;
        };
        match prefix.kind() {
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                let root = format!("{}:\\", char::from(letter));
                winsafe::GetDriveType(Some(&root)) == co::DRIVE::REMOTE
            }
            Prefix::Verbatim(_) | Prefix::DeviceNS(_) => false,
        }
    }

    fn probe(path: &Path) -> Option<String> {
        // Links and junctions are followed: what is written below a link lands
        // on the target's volume.
        let resolved = std::fs::canonicalize(path)
            .or_else(|_| std::path::absolute(path))
            .ok()?;
        if is_network(&resolved) {
            return None;
        }
        // The volume's root: a drive, or the folder a volume is mounted in.
        let root = winsafe::GetVolumePathName(resolved.to_str()?).ok()?;
        let mut name = String::new();
        winsafe::GetVolumeInformation(Some(&root), None, None, None, None, Some(&mut name)).ok()?;
        Some(name)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::info::{CaseSensitivity, NameLength, PathStyle, PermissionModel};
    use crate::vfs::VfsCaps;

    /// What `local_info` starts from on Windows.
    fn windows_info() -> FsInfo {
        let mut info = FsInfo::basic(
            VfsCaps::READ
                | VfsCaps::WRITE
                | VfsCaps::SYMLINK
                | VfsCaps::HARDLINK
                | VfsCaps::PERMISSIONS
                | VfsCaps::SET_ATTRIBUTES
                | VfsCaps::SET_TIMES,
        );
        info.traits = FsTraits::windows();
        info
    }

    #[test]
    fn fat_and_exfat_get_the_traits_of_the_shared_table() {
        for (name, fs_type, resolution, max) in [
            (
                "FAT",
                "vfat",
                Duration::from_secs(2),
                Some(u64::from(u32::MAX)),
            ),
            (
                "FAT32",
                "vfat",
                Duration::from_secs(2),
                Some(u64::from(u32::MAX)),
            ),
            ("exFAT", "exfat", Duration::from_millis(10), None),
        ] {
            let mut info = windows_info();
            apply(&mut info, name);
            assert_eq!(
                info.label,
                format!("Local file system ({fs_type})"),
                "{name}"
            );
            assert_eq!(info.traits.mtime_resolution, resolution, "{name}");
            assert_eq!(info.traits.max_file_size, max, "{name}");
            assert_eq!(info.traits.case, CaseSensitivity::InsensitivePreserving);
            assert_eq!(info.traits.path_style, PathStyle::Windows);
            assert_eq!(info.traits.permissions, PermissionModel::WindowsAttributes);
            assert_eq!(
                info.traits.names.max_length,
                Some(NameLength::Utf16Units(255))
            );
            assert!(
                !info
                    .caps
                    .intersects(VfsCaps::SYMLINK | VfsCaps::HARDLINK | VfsCaps::PERMISSIONS)
            );
            assert!(info.allows(VfsCaps::WRITE | VfsCaps::SET_ATTRIBUTES | VfsCaps::SET_TIMES));
        }
    }

    #[test]
    fn other_file_systems_keep_the_default() {
        for name in ["NTFS", "ReFS", "CDFS", "UDF", "", "FAT16x"] {
            let mut info = windows_info();
            apply(&mut info, name);
            assert_eq!(info, windows_info(), "{name}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_temporary_folder_has_a_file_system_and_unc_paths_are_not_asked() {
        assert_eq!(
            file_system_name(&std::env::temp_dir()).as_deref(),
            Some("NTFS")
        );
        assert_eq!(
            file_system_name(std::path::Path::new(r"\\localhost\c$\Windows")),
            None
        );
    }

    /// Run by hand with `LCMD_TEST_FAT32_DIR` naming a folder of a FAT32
    /// volume (a VHD on the test VM).
    #[cfg(windows)]
    #[test]
    #[ignore = "needs a FAT32 volume"]
    fn a_fat32_volume_is_recognised() {
        let Some(folder) = std::env::var_os("LCMD_TEST_FAT32_DIR") else {
            // Written past the capture of the test harness, for the runner to see.
            let _ = std::io::Write::write_all(
                &mut std::io::stderr(),
                b"\nSKIPPED: LCMD_TEST_FAT32_DIR names no folder of a FAT32 volume\n",
            );
            return;
        };
        let info = crate::local::local_info(&crate::location::Location::local(folder));
        assert_eq!(info.label, "Local file system (vfat)");
        assert!(!info.allows(VfsCaps::SYMLINK));
        assert_eq!(info.traits.max_file_size, Some(u64::from(u32::MAX)));
    }
}
