//! File-system properties of a location for display, grouped and labelled, built
//! from its [`FsInfo`], the mount (local paths on Linux) and the free space, so the
//! UI shows what depends on the file system without knowing each backend.

use std::time::Duration;

use crate::i18n::{Fill, gettext, ngettext};
use crate::n_;

use crate::vfs::{CaseSensitivity, HiddenModel, MountDetails, NameLength, PermissionModel};
use crate::{
    FreeSpace, FsInfo, LocalVfs, Location, PlatformServices, SizeFormat, VfsCaps, VfsRegistry,
};

/// One labelled value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropertyRow {
    /// Sentence case, without a colon.
    pub label: &'static str,
    pub value: String,
}

/// Rows under a heading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropertyGroup {
    pub title: &'static str,
    pub rows: Vec<PropertyRow>,
}

/// What [`describe`] knows beyond the [`FsInfo`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FsDetails {
    pub mount: Option<MountDetails>,
    pub space: Option<FreeSpace>,
}

/// Looks up the details of `location` and describes it. Blocking: resolves the info
/// (may hit the network for remote locations), reads the mount table and asks the
/// platform for free space; call it from a worker.
pub fn fs_properties(
    registry: &VfsRegistry,
    platform: &dyn PlatformServices,
    location: &Location,
    size_format: SizeFormat,
) -> Vec<PropertyGroup> {
    let info = registry.resolve(location).info(location);
    let details = FsDetails {
        mount: match location {
            Location::Local(path) if info.allows(VfsCaps::LOCAL_PATH) => LocalVfs::mount_of(path),
            _ => None,
        },
        space: platform.free_space(location).ok(),
    };
    describe(&info, &details, size_format)
}

fn row(label: &'static str, value: impl Into<String>) -> PropertyRow {
    PropertyRow {
        label,
        value: value.into(),
    }
}

/// The groups for a file system (pure): "File system" (type, mount, device, access),
/// "Space" (when known), "Names" and "Features". Empty groups are left out.
pub fn describe(info: &FsInfo, details: &FsDetails, size_format: SizeFormat) -> Vec<PropertyGroup> {
    let mut groups = Vec::new();

    let mut general = vec![row(
        n_!("Type"),
        details.mount.as_ref().map_or_else(
            || crate::policy::short_name(info).into_owned(),
            |mount| display_fs_type(&mount.fs_type),
        ),
    )];
    if details.mount.is_some() || info.label != crate::policy::short_name(info) {
        general.push(row(n_!("Backend"), info.label.as_ref()));
    }
    if let Some(mount) = &details.mount {
        general.push(row(
            n_!("Mount point"),
            mount.mount_point.display().to_string(),
        ));
        if !mount.source.is_empty() {
            general.push(row(n_!("Device"), mount.source.clone()));
        }
        general.push(row(n_!("Device number"), mount.device.clone()));
    }
    general.push(row(
        n_!("Access"),
        info.read_only.map_or_else(
            || gettext("Read and write"),
            |reason| {
                // Translators: {reason} is a short explanation starting with a lowercase
                // letter, e.g. "the file system is mounted read-only".
                gettext("Read-only: {reason}")
                    .fill(&[("reason", &lower_first(reason.description()))])
            },
        ),
    ));
    groups.push(PropertyGroup {
        title: n_!("File system"),
        rows: general,
    });

    if let Some(space) = details.space.filter(|space| space.total > 0) {
        let used = space.total.saturating_sub(space.available);
        let percent = used.saturating_mul(100) / space.total;
        groups.push(PropertyGroup {
            title: n_!("Space"),
            rows: vec![
                row(n_!("Total"), size_format.format(space.total)),
                row(n_!("Available"), size_format.format(space.available)),
                row(
                    n_!("Used"),
                    // Translators: {size} is a size such as "1.5 GiB", {percent} a number 0-100.
                    gettext("{size} ({percent} %)")
                        .fill(&[("size", &size_format.format(used)), ("percent", &percent)]),
                ),
            ],
        });
    }

    let traits = &info.traits;
    groups.push(PropertyGroup {
        title: n_!("Names"),
        rows: vec![
            row(
                n_!("Case"),
                match traits.case {
                    CaseSensitivity::Sensitive => gettext("Case-sensitive"),
                    CaseSensitivity::Insensitive => gettext("Not case-sensitive"),
                    CaseSensitivity::InsensitivePreserving => {
                        gettext("Not case-sensitive, case preserved")
                    }
                },
            ),
            row(
                n_!("Maximum name length"),
                match traits.names.max_length {
                    Some(NameLength::Bytes(max)) => ngettext("{n} byte", "{n} bytes", max as u64),
                    Some(NameLength::Utf16Units(max)) => {
                        ngettext("{n} character", "{n} characters", max as u64)
                    }
                    None => gettext("No limit"),
                },
            ),
            row(
                n_!("Hidden entries"),
                match traits.hidden {
                    HiddenModel::DotPrefix => gettext("Names starting with a dot"),
                    HiddenModel::Attribute => gettext("Hidden attribute"),
                    HiddenModel::Both => gettext("Hidden attribute or a name starting with a dot"),
                    HiddenModel::None => gettext("None"),
                },
            ),
        ],
    });

    // Translators: the following lowercase phrases are joined with commas into the
    // "Supports" value, e.g. "Symbolic links, hard links, trash".
    let features: Vec<String> = [
        (VfsCaps::SYMLINK, n_!("symbolic links")),
        (VfsCaps::HARDLINK, n_!("hard links")),
        (VfsCaps::TRASH, n_!("trash")),
        (VfsCaps::WATCH, n_!("change notifications")),
        (VfsCaps::PERMISSIONS, n_!("changing permissions")),
        (VfsCaps::OWNERSHIP, n_!("changing owners")),
        (VfsCaps::SET_TIMES, n_!("changing times")),
        (VfsCaps::SET_ATTRIBUTES, n_!("changing attributes")),
        (VfsCaps::SERVER_SIDE_COPY, n_!("server-side copies")),
        (VfsCaps::ATOMIC_REPLACE, n_!("atomic file replacement")),
    ]
    .into_iter()
    .filter(|(cap, _)| info.allows(*cap))
    .map(|(_, name)| gettext(name))
    .collect();
    groups.push(PropertyGroup {
        title: n_!("Features"),
        rows: vec![
            row(
                n_!("Permissions"),
                match traits.permissions {
                    PermissionModel::Posix => gettext("Unix permissions, owner and group"),
                    PermissionModel::WindowsAttributes => gettext("Windows attributes"),
                    PermissionModel::None => gettext("None"),
                },
            ),
            row(
                n_!("Time resolution"),
                format_resolution(traits.mtime_resolution),
            ),
            row(
                n_!("Maximum file size"),
                traits.max_file_size.map_or_else(
                    || gettext("No limit"),
                    |max| size_format.format(max.saturating_add(1)),
                ),
            ),
            row(
                n_!("Supports"),
                if features.is_empty() {
                    gettext("Reading only")
                } else {
                    upper_first(&features.join(", "))
                },
            ),
        ],
    });
    groups
}

/// A kernel file-system type for display: `vfat` → "FAT (vfat)", `ext4` → "ext4".
fn display_fs_type(fs_type: &str) -> String {
    let label = format!("Local file system ({fs_type})");
    let info = FsInfo {
        label: label.into(),
        ..FsInfo::basic(VfsCaps::READ)
    };
    let name = crate::policy::short_name(&info).into_owned();
    if name == fs_type {
        name
    } else {
        format!("{name} ({fs_type})")
    }
}

/// "1 ns", "100 ns", "1 µs", "10 ms", "2 s".
fn format_resolution(resolution: Duration) -> String {
    let nanos = resolution.as_nanos();
    if nanos == 0 {
        gettext("Exact")
    } else if nanos < 1_000 {
        format!("{nanos} ns")
    } else if nanos < 1_000_000 {
        format!("{} µs", nanos / 1_000)
    } else if nanos < 1_000_000_000 {
        format!("{} ms", nanos / 1_000_000)
    } else {
        format!("{} s", resolution.as_secs())
    }
}

fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map_or_else(String::new, |ch| ch.to_lowercase().chain(chars).collect())
}

fn upper_first(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map_or_else(String::new, |ch| ch.to_uppercase().chain(chars).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs::{FsTraits, ReadOnlyReason};

    fn value<'a>(groups: &'a [PropertyGroup], title: &str, label: &str) -> Option<&'a str> {
        groups
            .iter()
            .find(|group| group.title == title)?
            .rows
            .iter()
            .find(|row| row.label == label)
            .map(|row| row.value.as_str())
    }

    #[test]
    fn describes_a_fat_mount_with_space() {
        let info = FsInfo {
            label: "Local file system (vfat)".into(),
            traits: FsTraits {
                case: CaseSensitivity::InsensitivePreserving,
                names: crate::NameRules::windows(),
                hidden: HiddenModel::Both,
                permissions: PermissionModel::None,
                mtime_resolution: Duration::from_secs(2),
                max_file_size: Some(u64::from(u32::MAX)),
                ..FsTraits::posix()
            },
            ..FsInfo::basic(VfsCaps::READ | VfsCaps::WRITE | VfsCaps::SET_TIMES)
        };
        let details = FsDetails {
            mount: Some(MountDetails {
                mount_point: "/media/me/STICK".into(),
                fs_type: "vfat".into(),
                source: "/dev/sdb1".into(),
                device: "8:17".into(),
                read_only: false,
            }),
            space: Some(FreeSpace {
                available: 1 << 30,
                total: 4 << 30,
            }),
        };
        let groups = describe(&info, &details, SizeFormat::AutoIec);
        let titles: Vec<_> = groups.iter().map(|group| group.title).collect();
        assert_eq!(titles, ["File system", "Space", "Names", "Features"]);
        assert_eq!(value(&groups, "File system", "Type"), Some("FAT (vfat)"));
        assert_eq!(
            value(&groups, "File system", "Mount point"),
            Some("/media/me/STICK")
        );
        assert_eq!(value(&groups, "File system", "Device"), Some("/dev/sdb1"));
        assert_eq!(
            value(&groups, "File system", "Access"),
            Some("Read and write")
        );
        let total = SizeFormat::AutoIec.format(4 << 30);
        assert_eq!(value(&groups, "Space", "Total"), Some(total.as_str()));
        let used = format!("{} (75 %)", SizeFormat::AutoIec.format(3 << 30));
        assert_eq!(value(&groups, "Space", "Used"), Some(used.as_str()));
        assert_eq!(
            value(&groups, "Names", "Case"),
            Some("Not case-sensitive, case preserved")
        );
        assert_eq!(
            value(&groups, "Names", "Maximum name length"),
            Some("255 characters")
        );
        assert_eq!(value(&groups, "Features", "Permissions"), Some("None"));
        assert_eq!(value(&groups, "Features", "Time resolution"), Some("2 s"));
        assert_eq!(
            value(&groups, "Features", "Maximum file size"),
            Some(total.as_str())
        );
        assert_eq!(
            value(&groups, "Features", "Supports"),
            Some("Changing times")
        );
    }

    #[test]
    fn describes_a_read_only_archive_without_mount_or_space() {
        let info = FsInfo {
            kind: crate::FsKind::new("archive/zip"),
            label: "ZIP archive".into(),
            read_only: Some(ReadOnlyReason::Format),
            ..FsInfo::basic(VfsCaps::READ)
        };
        let groups = describe(&info, &FsDetails::default(), SizeFormat::AutoIec);
        assert!(groups.iter().all(|group| group.title != "Space"));
        assert_eq!(value(&groups, "File system", "Type"), Some("ZIP archive"));
        assert_eq!(value(&groups, "File system", "Backend"), None);
        assert_eq!(
            value(&groups, "File system", "Access"),
            Some("Read-only: this format cannot be modified")
        );
        assert_eq!(value(&groups, "Features", "Supports"), Some("Reading only"));
        assert_eq!(value(&groups, "Features", "Time resolution"), Some("1 ns"));
    }

    #[test]
    fn local_properties_include_the_mount_on_linux() {
        let directory = tempfile::tempdir().unwrap();
        let location = Location::local(directory.path());
        let groups = fs_properties(
            &VfsRegistry::default(),
            &crate::BasicPlatform,
            &location,
            SizeFormat::AutoIec,
        );
        assert!(value(&groups, "File system", "Type").is_some());
        assert_eq!(
            value(&groups, "File system", "Mount point").is_some(),
            cfg!(target_os = "linux")
        );
        assert!(value(&groups, "Space", "Total").is_some());
    }
}
