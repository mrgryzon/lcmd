use std::path::{Path, PathBuf};

use crate::i18n::{Fill, gettext};
use crate::{Location, VfsError};

pub mod app_list;
#[cfg(target_os = "linux")]
pub mod basic_unix;
#[cfg(windows)]
#[allow(unsafe_code)]
mod basic_windows;
pub mod blockers;
#[cfg(windows)]
#[allow(unsafe_code)]
mod blockers_windows;
pub mod elevate;
pub mod folder_access;
pub mod folder_watch;
pub mod fonts;
pub use lcmd_formats::host_env;
pub mod cannot_recycle;
pub mod icon_themes;
pub mod launch;
pub mod locale;
pub mod open_safety;
pub mod packaged_app;
pub mod plugins;
#[cfg(windows)]
pub(crate) use lcmd_vfs::probe;
pub mod quoted;
pub mod running_program;
pub mod shell_icons;
pub mod shell_open;
pub mod shells;
pub mod updates;
pub mod web_address;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod window_placement;
pub mod winpath;
pub mod wsl;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub trash: bool,
    pub unix_perms: bool,
    pub windows_attrs: bool,
    /// Comments can be kept in extended attributes (`user.xdg.comment`).
    pub xattr_comments: bool,
    pub archive_support: bool,
    pub seven_zip: bool,
    pub unrar: bool,
    pub network_gvfs: bool,
    /// `GVfs` serves SFTP, so the built-in client is a choice.
    pub gvfs_sftp: bool,
    /// `GVfs` serves FTP or FTPS, so the built-in client is a choice.
    pub gvfs_ftp: bool,
    /// An SSH agent answers, which keys can be added to (set by the app).
    pub ssh_agent: bool,
    /// That agent can ask before it uses a key (set by the app).
    pub ssh_agent_confirm: bool,
    pub terminal_embedded: bool,
    pub flatpak_sandbox: bool,
    pub appimage: bool,
    /// The toolkit supports overriding the accent colour (set by the app).
    pub accent_colors: bool,
    /// lcmd looks for its own new releases (Windows: elsewhere packages
    /// update it).
    pub update_check: bool,
    /// The system has a context menu of its own that lcmd can open (Windows).
    pub system_menu: bool,
}

impl Capabilities {
    fn detect(has_env: impl Fn(&str) -> bool, flatpak_info_exists: bool) -> Self {
        Self {
            trash: cfg!(any(target_os = "linux", windows)),
            unix_perms: cfg!(unix),
            windows_attrs: cfg!(windows),
            xattr_comments: cfg!(target_os = "linux"),
            archive_support: true,
            seven_zip: command_on_path("7z", std::env::var_os("PATH").as_deref()),
            unrar: command_on_path("unrar", std::env::var_os("PATH").as_deref()),
            network_gvfs: false,
            gvfs_sftp: false,
            gvfs_ftp: false,
            ssh_agent: false,
            ssh_agent_confirm: false,
            terminal_embedded: false,
            flatpak_sandbox: cfg!(target_os = "linux")
                && (flatpak_info_exists || has_env("FLATPAK_ID")),
            appimage: cfg!(target_os = "linux") && has_env("APPIMAGE"),
            accent_colors: false,
            update_check: cfg!(windows),
            system_menu: cfg!(windows),
        }
    }
}

fn command_on_path(name: &str, path: Option<&std::ffi::OsStr>) -> bool {
    let Some(path) = path else {
        return false;
    };
    std::env::split_paths(path).any(|directory| {
        let candidate = directory.join(name);
        let found = executable_file(&candidate);
        #[cfg(windows)]
        let found = found || executable_file(&directory.join(format!("{name}.exe")));
        found
    })
}

#[cfg(unix)]
fn executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn executable_file(path: &Path) -> bool {
    path.is_file()
}

/// What a volume is, for choosing its icon and heading (only Windows tells).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VolumeKind {
    #[default]
    Fixed,
    Removable,
    Optical,
    Network,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub location: Location,
    pub name: String,
    pub filesystem: Option<String>,
    pub kind: VolumeKind,
    /// `false` for a drive that did not answer (a network drive whose server
    /// is gone): it is listed from what the system remembers about it.
    pub available: bool,
}

/// How a Windows drive is named in the places list and the status line: its
/// volume label (or a generic name for its kind) and its letter, like
/// Explorer's "System (C:)". A network drive is named after its share.
#[must_use]
pub fn drive_display_name(
    letter: char,
    kind: VolumeKind,
    label: Option<&str>,
    remote_share: Option<&str>,
) -> String {
    let letter = letter.to_ascii_uppercase();
    let label = label.map(str::trim).filter(|label| !label.is_empty());
    let share = remote_share
        .map(|share| share.trim().trim_end_matches('\\'))
        .filter(|share| !share.is_empty());
    let name = match (kind, label, share) {
        (VolumeKind::Network, _, Some(share)) => {
            // `\\server\share` reads best as "share on server".
            let trimmed = share.trim_start_matches('\\');
            match trimmed.split_once('\\') {
                Some((server, name)) if !server.is_empty() && !name.is_empty() => {
                    // Translators: a network share "{name}" on the computer "{server}".
                    gettext("{name} on {server}").fill(&[("name", &name), ("server", &server)])
                }
                _ => trimmed.to_owned(),
            }
        }
        (_, Some(label), _) => label.to_owned(),
        (VolumeKind::Fixed, None, _) => gettext("Local disk"),
        (VolumeKind::Removable, None, _) => gettext("Removable disk"),
        (VolumeKind::Optical, None, _) => gettext("Optical drive"),
        (VolumeKind::Network, None, None) => gettext("Network drive"),
    };
    // Translators: a Windows drive: {name} is its label, {letter} its drive letter.
    gettext("{name} ({letter}:)").fill(&[("name", &name), ("letter", &letter)])
}

pub use lcmd_vfs::vfs::FreeSpace;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserDirs {
    pub home: Option<PathBuf>,
    pub desktop: Option<PathBuf>,
    pub documents: Option<PathBuf>,
    pub downloads: Option<PathBuf>,
    pub music: Option<PathBuf>,
    pub pictures: Option<PathBuf>,
    pub public: Option<PathBuf>,
    pub templates: Option<PathBuf>,
    pub videos: Option<PathBuf>,
}

pub trait PlatformServices: Send + Sync {
    fn volumes(&self) -> Result<Vec<Volume>, VfsError>;
    fn user_dirs(&self) -> UserDirs;
    fn free_space(&self, loc: &Location) -> Result<FreeSpace, VfsError>;
    fn open_default(&self, loc: &Location) -> Result<(), VfsError>;
    fn trash(&self, locs: &[Location]) -> Result<(), VfsError>;
    fn reveal(&self, loc: &Location) -> Result<(), VfsError>;
    fn capabilities(&self) -> Capabilities;
    fn set_attributes(
        &self,
        _loc: &Location,
        _unix_mode: Option<u32>,
        _windows_flags: Option<u32>,
    ) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct BasicPlatform;

/// `SetFileAttributesW` (0 becomes `FILE_ATTRIBUTE_NORMAL`).
#[cfg(windows)]
pub(crate) fn set_windows_attributes(path: &Path, attributes: u32) -> std::io::Result<()> {
    basic_windows::set_attributes(path, attributes)
}

/// Whether the process token is elevated (see `elevate::running_as_administrator`).
#[cfg(windows)]
pub(crate) fn process_is_elevated() -> bool {
    basic_windows::process_is_elevated()
}

/// The trash crate prints its errors as Rust values (`FileSystem { path: …`):
/// each becomes the system's error, so that permission, full disk, read-only
/// and "not found" read as elsewhere, or a sentence of its own. On Windows an
/// item in use becomes the system's sharing violation, so that the message
/// reads as one and names the program.
pub(crate) fn trash_error(error: trash::Error) -> std::io::Error {
    use std::io::{Error, ErrorKind};
    match error {
        // The crate's freedesktop implementation, the one used on Linux.
        #[cfg(all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ))]
        trash::Error::FileSystem { source, .. } => source,
        trash::Error::Os { code, description } => os_trash_error(code, description),
        trash::Error::Unknown { .. } => {
            Error::other(gettext("no trash folder could be found or used"))
        }
        trash::Error::TargetedRoot => Error::other(gettext(
            "the top folder of a file system cannot be moved to the trash",
        )),
        trash::Error::CouldNotAccess { target } => Error::other(
            // Translators: {path} is a file or folder.
            gettext("{path} does not exist or may not be accessed").fill(&[("path", &target)]),
        ),
        trash::Error::CanonicalizePath { original } => Error::other(
            // Translators: {path} is a file or folder.
            gettext("the full path of {path} could not be worked out")
                .fill(&[("path", &original.display())]),
        ),
        trash::Error::ConvertOsString { original } => Error::other(
            // Translators: {name} is the name of a file or folder.
            gettext("the name {name} is not valid text")
                .fill(&[("name", &original.to_string_lossy())]),
        ),
        // The name is taken where the item would go back to.
        trash::Error::RestoreCollision { .. } => ErrorKind::AlreadyExists.into(),
        trash::Error::RestoreTwins { path, .. } => Error::other(
            // Translators: {path} is the file or folder that items in the trash came from.
            gettext("more than one item in the trash would be restored to {path}")
                .fill(&[("path", &path.display())]),
        ),
    }
}

#[cfg(windows)]
fn os_trash_error(code: i32, description: String) -> std::io::Error {
    // COPYENGINE_E_SHARING_VIOLATION_SRC and _DEST, and the Win32
    // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION as `HRESULT`s.
    let code = u32::from_ne_bytes(code.to_ne_bytes());
    if let Some(reason) = cannot_recycle::CannotRecycle::from_code(code) {
        return std::io::Error::other(reason);
    }
    match code {
        0x8027_0027 | 0x8027_0028 | 0x8007_0020 => std::io::Error::from_raw_os_error(32),
        0x8007_0021 => std::io::Error::from_raw_os_error(33),
        _ => crate::plain_error::shell_refusal(code, description),
    }
}

/// Elsewhere the code is the number of a system error.
#[cfg(not(windows))]
fn os_trash_error(code: i32, _description: String) -> std::io::Error {
    std::io::Error::from_raw_os_error(code)
}

/// Moves `paths` (of `locs`) to the trash one by one and stops at the first
/// that fails.
#[cfg(target_os = "linux")]
fn trash_on_linux(locs: &[Location], paths: &[&Path]) -> Result<(), VfsError> {
    let failed = |loc: &Location, error| VfsError::from_io(loc, error);
    let places = crate::trash::Places::current().map_err(|error| failed(&locs[0], error))?;
    for (loc, path) in locs.iter().zip(paths) {
        places.put(path).map_err(|error| failed(loc, error))?;
    }
    Ok(())
}

fn local_path(loc: &Location) -> Result<&Path, VfsError> {
    match loc {
        Location::Local(path) => Ok(path),
        _ => Err(VfsError::Unsupported),
    }
}

impl PlatformServices for BasicPlatform {
    fn volumes(&self) -> Result<Vec<Volume>, VfsError> {
        #[cfg(target_os = "linux")]
        return basic_unix::volumes();
        #[cfg(windows)]
        return basic_windows::volumes();
        #[cfg(not(any(target_os = "linux", windows)))]
        Err(VfsError::Unsupported)
    }

    fn user_dirs(&self) -> UserDirs {
        let Some(dirs) = directories::UserDirs::new() else {
            return UserDirs::default();
        };
        UserDirs {
            home: Some(dirs.home_dir().to_path_buf()),
            desktop: dirs.desktop_dir().map(Path::to_path_buf),
            documents: dirs.document_dir().map(Path::to_path_buf),
            downloads: dirs.download_dir().map(Path::to_path_buf),
            music: dirs.audio_dir().map(Path::to_path_buf),
            pictures: dirs.picture_dir().map(Path::to_path_buf),
            public: dirs.public_dir().map(Path::to_path_buf),
            templates: dirs.template_dir().map(Path::to_path_buf),
            videos: dirs.video_dir().map(Path::to_path_buf),
        }
    }

    fn free_space(&self, loc: &Location) -> Result<FreeSpace, VfsError> {
        let path = local_path(loc)?;
        #[cfg(target_os = "linux")]
        return basic_unix::free_space(path).map_err(|e| VfsError::from_io(loc, e));
        #[cfg(windows)]
        return basic_windows::free_space(path).map_err(|e| VfsError::from_io(loc, e));
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = path;
            Err(VfsError::Unsupported)
        }
    }

    fn open_default(&self, loc: &Location) -> Result<(), VfsError> {
        open::that_detached(local_path(loc)?).map_err(|e| VfsError::from_io(loc, e))
    }

    fn trash(&self, locs: &[Location]) -> Result<(), VfsError> {
        let paths = locs.iter().map(local_path).collect::<Result<Vec<_>, _>>()?;
        if paths.is_empty() {
            return Ok(());
        }
        // The Recycle Bin takes `notes.` for `notes` (the shell drops the
        // dot), which would throw away another file: nothing is moved then.
        #[cfg(windows)]
        if let Some(path) = paths
            .iter()
            .find(|path| winpath::needs_verbatim(&path.to_string_lossy()))
        {
            let spelled = path.to_string_lossy();
            return Err(VfsError::Io {
                location: spelled.trim_start_matches(r"\\?\").to_owned(),
                source: std::io::Error::other(cannot_recycle::CannotRecycle::Name),
            });
        }
        #[cfg(target_os = "linux")]
        {
            trash_on_linux(locs, &paths)
        }
        #[cfg(not(target_os = "linux"))]
        trash::delete_all(paths).map_err(|e| {
            let location = locs
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            VfsError::from_io(&location, trash_error(e))
        })
    }

    fn reveal(&self, loc: &Location) -> Result<(), VfsError> {
        let path = local_path(loc)?;
        #[cfg(windows)]
        return basic_windows::reveal(path).map_err(|e| VfsError::from_io(loc, e));
        #[cfg(not(windows))]
        {
            // The basic backend can open the parent; selecting the file needs a desktop bridge.
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| {
                    if path.has_root() {
                        path
                    } else {
                        Path::new(".")
                    }
                });
            open::that_detached(parent).map_err(|e| VfsError::from_io(loc, e))
        }
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::detect(
            |name| std::env::var_os(name).is_some_and(|value| !value.is_empty()),
            Path::new("/.flatpak-info").exists(),
        )
    }

    fn set_attributes(
        &self,
        loc: &Location,
        unix_mode: Option<u32>,
        windows_flags: Option<u32>,
    ) -> Result<(), VfsError> {
        let path = local_path(loc)?;
        #[cfg(unix)]
        let _ = windows_flags;
        #[cfg(windows)]
        let _ = unix_mode;
        #[cfg(not(any(unix, windows)))]
        let _ = (unix_mode, windows_flags);
        #[cfg(unix)]
        if let Some(mode) = unix_mode {
            use std::os::unix::fs::PermissionsExt;
            let permissions = std::fs::Permissions::from_mode(mode & 0o7777);
            std::fs::set_permissions(path, permissions)
                .map_err(|error| VfsError::from_io(loc, error))?;
        }
        #[cfg(windows)]
        if let Some(flags) = windows_flags {
            basic_windows::set_attributes(path, flags)
                .map_err(|error| VfsError::from_io(loc, error))?;
        }
        #[cfg(not(any(unix, windows)))]
        return Err(VfsError::Unsupported);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    /// Every failure of the trash crate reads as words, never as a Rust value.
    #[test]
    fn trash_errors_are_sentences() {
        use crate::VfsError;

        let text = || "files".to_owned();
        let path = || std::path::PathBuf::from("/data/files");
        let cases = [
            (
                trash::Error::Unknown {
                    description: text(),
                },
                "could be found or used",
            ),
            (trash::Error::TargetedRoot, "top folder"),
            (
                trash::Error::CouldNotAccess { target: text() },
                "files does not exist",
            ),
            (
                trash::Error::CanonicalizePath { original: path() },
                "/data/files",
            ),
            (
                trash::Error::ConvertOsString {
                    original: "name".into(),
                },
                "name",
            ),
            (
                trash::Error::RestoreCollision {
                    path: path(),
                    remaining_items: Vec::new(),
                },
                "exists",
            ),
            (
                trash::Error::RestoreTwins {
                    path: path(),
                    items: Vec::new(),
                },
                "more than one item",
            ),
        ];
        for (error, expected) in cases {
            let shown = VfsError::from_io(&"/data/x", super::trash_error(error)).to_string();
            assert!(shown.contains(expected), "{shown}");
            assert!(!shown.contains('{') && !shown.contains("Os {"), "{shown}");
        }

        // The system's errors read as everywhere else.
        #[cfg(unix)]
        for (kind, expected) in {
            use std::io::ErrorKind;
            [
                (ErrorKind::PermissionDenied, "permission denied: /data/x"),
                (ErrorKind::NotFound, "location not found: /data/x"),
                (ErrorKind::StorageFull, "I/O error at /data/x: "),
                (ErrorKind::ReadOnlyFilesystem, "I/O error at /data/x: "),
            ]
        } {
            let error = trash::Error::FileSystem {
                path: "files".into(),
                source: kind.into(),
            };
            let shown = VfsError::from_io(&"/data/x", super::trash_error(error)).to_string();
            assert!(shown.starts_with(expected), "{shown}");
            assert!(!shown.contains('{') && !shown.contains("Os {"), "{shown}");
        }
    }

    use super::*;

    #[test]
    fn sandbox_detection_uses_injected_environment() {
        let none = Capabilities::detect(|_| false, false);
        assert!(!none.flatpak_sandbox && !none.appimage);
        let both = Capabilities::detect(|name| matches!(name, "FLATPAK_ID" | "APPIMAGE"), false);
        assert_eq!(both.flatpak_sandbox, cfg!(target_os = "linux"));
        assert_eq!(both.appimage, cfg!(target_os = "linux"));
        let marker = Capabilities::detect(|_| false, true);
        assert_eq!(marker.flatpak_sandbox, cfg!(target_os = "linux"));
    }

    #[test]
    fn appimage_detection_requires_a_nonempty_appimage_marker() {
        let absent = Capabilities::detect(|_| false, false);
        let present = Capabilities::detect(|name| name == "APPIMAGE", false);

        assert!(!absent.appimage);
        assert_eq!(present.appimage, cfg!(target_os = "linux"));
        assert!(!present.flatpak_sandbox);
    }

    #[test]
    fn rejects_nonlocal_locations_before_trashing_anything() {
        let locations = [
            Location::local("does-not-exist"),
            Location::Remote {
                uri: "sftp://host/file".into(),
            },
        ];
        assert!(matches!(
            BasicPlatform.trash(&locations),
            Err(VfsError::Unsupported)
        ));
        assert!(matches!(
            BasicPlatform.free_space(&locations[1]),
            Err(VfsError::Unsupported)
        ));
        assert!(BasicPlatform.trash(&[]).is_ok());
    }

    #[test]
    fn drives_are_named_like_explorer_does() {
        use VolumeKind::{Fixed, Network, Optical, Removable};
        let name = drive_display_name;
        assert_eq!(name('c', Fixed, Some("System"), None), "System (C:)");
        assert_eq!(name('D', Fixed, Some("  "), None), "Local disk (D:)");
        assert_eq!(name('E', Removable, None, None), "Removable disk (E:)");
        assert_eq!(name('F', Removable, Some("CAMERA"), None), "CAMERA (F:)");
        assert_eq!(name('G', Optical, None, None), "Optical drive (G:)");
        assert_eq!(
            name('Z', Network, None, Some(r"\\nas\media")),
            "media on nas (Z:)"
        );
        assert_eq!(
            name('Y', Network, Some("ignored"), Some(r"\\nas\a\b")),
            "a\\b on nas (Y:)"
        );
        assert_eq!(name('X', Network, None, None), "Network drive (X:)");
        assert_eq!(name('W', Network, Some("Share"), None), "Share (W:)");
    }

    #[cfg(unix)]
    #[test]
    fn set_attributes_changes_unix_mode() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("mode.txt");
        std::fs::write(&file, b"mode").unwrap();
        BasicPlatform
            .set_attributes(&Location::local(&file), Some(0o640), None)
            .unwrap();
        assert_eq!(
            std::fs::metadata(file).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn free_space_for_current_directory_is_positive() {
        let space = BasicPlatform.free_space(&Location::local(".")).unwrap();
        assert!(space.available > 0);
        assert!(space.total >= space.available);
        let executable = std::env::current_exe().unwrap();
        assert!(
            BasicPlatform
                .free_space(&Location::local(executable))
                .is_ok()
        );
        assert!(
            BasicPlatform
                .free_space(&Location::local("nonexistent-lcmd-platform-test-entry"))
                .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn optional_archive_tools_are_detected_only_when_executable_on_path() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let tool = directory.path().join("7z");
        std::fs::write(&tool, b"").unwrap();
        let path = directory.path().as_os_str();
        assert!(!command_on_path("7z", Some(path)));
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(command_on_path("7z", Some(path)));
        assert!(!command_on_path("unrar", Some(path)));
    }
}
