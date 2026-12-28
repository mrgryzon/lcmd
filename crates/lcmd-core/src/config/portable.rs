//! Portable mode: lcmd keeps everything it writes next to the program.
//!
//! The switch is a folder named [`DATA_DIR_NAME`] (`lcmd-data`) beside the
//! program. One folder is both the switch and the place: nothing else has to
//! be created, a zip ships it empty, and a user turns the mode on or off by
//! creating or deleting it (a separate marker file would need the data folder
//! next to it anyway). "Beside the program" is the folder of the executable
//! (symlinks resolved; when that folder is called `bin`, as in the Windows zip,
//! also the folder above it), or the folder of the `AppImage` file (`$APPIMAGE`),
//! not the mount point of its image.
//!
//! The order of resolution for every folder lcmd writes to is: the
//! `--config-dir` option, `LCMD_CONFIG_DIR`, the portable folder, the
//! platform's default folders (see [`resolve_order`]).
//!
//! The marker is ignored in a Flatpak sandbox and in a program folder of a
//! system installation (`/usr` on Unix, `Program Files` on Windows: a `.deb`
//! or an MSI installation), because those folders are read-only for the user;
//! [`Mode::Ignored`] says why and the diagnostic header repeats it.
//!
//! Paths in the settings that point into the program's folder (or, on
//! Windows, to its drive) are stored as `${portable}` and `${portable-drive}`
//! (see [`PathMap`]), so a stick keeps working under another drive letter.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::schema::Config;

/// The folder beside the program that switches portable mode on and holds the
/// data.
pub const DATA_DIR_NAME: &str = "lcmd-data";
/// Stands for the program's folder in a stored path.
pub const PROGRAM_PREFIX: &str = "${portable}";
/// Stands for the program's drive (`E:`) in a stored path.
pub const DRIVE_PREFIX: &str = "${portable-drive}";

/// Why an existing marker has no effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IgnoredReason {
    /// Running in a Flatpak sandbox.
    Flatpak,
    /// The program is installed in a system folder (a package or an MSI).
    SystemInstall,
}

/// Whether portable mode is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// No marker beside the program.
    Off,
    /// The marker exists: everything goes to `data_dir`.
    On {
        program_dir: PathBuf,
        data_dir: PathBuf,
    },
    /// There is a marker, but it must not be used.
    Ignored(IgnoredReason),
}

/// What [`detect`] looks at; the application builds it from the environment,
/// tests build their own.
#[derive(Clone, Debug, Default)]
pub struct Probe {
    /// The path of the running executable.
    pub exe: Option<PathBuf>,
    /// `$APPIMAGE`: the `AppImage` file.
    pub appimage: Option<PathBuf>,
    /// Running in a Flatpak sandbox.
    pub flatpak: bool,
    /// Folders of system installations: a program below one is installed.
    pub system_prefixes: Vec<PathBuf>,
}

impl Probe {
    /// The facts of this process.
    #[must_use]
    pub fn from_environment() -> Self {
        let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
        let mut system_prefixes: Vec<PathBuf> = Vec::new();
        if cfg!(windows) {
            for name in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
                system_prefixes.extend(var(name).map(PathBuf::from));
            }
        } else {
            system_prefixes.extend(["/usr", "/bin", "/sbin", "/lib"].map(PathBuf::from));
        }
        Self {
            exe: std::env::current_exe().ok(),
            appimage: var("APPIMAGE").map(PathBuf::from),
            flatpak: var("FLATPAK_ID").is_some() || Path::new("/.flatpak-info").exists(),
            system_prefixes,
        }
    }
}

/// `canonicalize` without the `\\?\` prefix Windows adds (a program folder
/// in that spelling would match no stored path and show up odd in the log).
fn canonical(path: &Path) -> PathBuf {
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if cfg!(windows) {
        PathBuf::from(crate::platform::winpath::normalize(&resolved.to_string_lossy()).into_owned())
    } else {
        resolved
    }
}

/// The folders where the marker is looked for, in order: the `AppImage` file's
/// folder; otherwise the executable's folder (symlinks resolved) and, when the
/// executable is in a folder named `bin` (the layout of the Windows zip), the
/// folder above it, so that the data folder sits at the top of the unpacked
/// tree.
fn candidates(probe: &Probe) -> Vec<PathBuf> {
    if let Some(image) = &probe.appimage {
        let image = canonical(image);
        return image.parent().map(Path::to_path_buf).into_iter().collect();
    }
    let Some(exe) = &probe.exe else {
        return Vec::new();
    };
    let exe = canonical(exe);
    let Some(folder) = exe.parent() else {
        return Vec::new();
    };
    let mut result = vec![folder.to_path_buf()];
    if folder
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("bin"))
        && let Some(above) = folder.parent()
    {
        result.push(above.to_path_buf());
    }
    result
}

/// Decides whether portable mode is on for `probe`.
#[must_use]
pub fn detect(probe: &Probe) -> Mode {
    let Some(program_dir) = candidates(probe)
        .into_iter()
        .find(|folder| folder.join(DATA_DIR_NAME).is_dir())
    else {
        return Mode::Off;
    };
    let data_dir = program_dir.join(DATA_DIR_NAME);
    if probe.flatpak {
        return Mode::Ignored(IgnoredReason::Flatpak);
    }
    // An AppImage is a file the user put somewhere, never an installation.
    if probe.appimage.is_none()
        && probe
            .system_prefixes
            .iter()
            .any(|prefix| program_dir.starts_with(canonical(prefix)))
    {
        return Mode::Ignored(IgnoredReason::SystemInstall);
    }
    Mode::On {
        program_dir,
        data_dir,
    }
}

/// Where the data goes, in the order of precedence: the first that applies
/// wins. Pure, so the order is tested without touching the process.
#[must_use]
pub fn resolve_order(
    option: Option<&Path>,
    variable: Option<&Path>,
    portable: Option<&Path>,
    platform_default: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    option
        .or(variable)
        .or(portable)
        .map(Path::to_path_buf)
        .or_else(platform_default)
}

struct State {
    mode: Mode,
    /// A folder was chosen with `--config-dir` or `LCMD_CONFIG_DIR`: the
    /// marker does not apply.
    explicit: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    mode: Mode::Off,
    explicit: false,
});

fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    let mut guard = STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut guard)
}

/// Looks at `probe` and remembers the result for the whole process. Call it
/// once, first thing; `config_dir` is the `--config-dir` option. Returns the
/// mode (what [`mode`] answers afterwards).
pub fn init(probe: &Probe, config_dir: Option<&Path>) -> Mode {
    let explicit = config_dir.is_some()
        || std::env::var_os("LCMD_CONFIG_DIR").is_some_and(|value| !value.is_empty());
    let mode = detect(probe);
    with_state(|state| {
        state.mode = mode.clone();
        state.explicit = explicit;
    });
    lcmd_vfs::temp::set_provider(crate::fileops::open_temp::portable_root);
    mode
}

/// The detected mode (off before [`init`]).
#[must_use]
pub fn mode() -> Mode {
    with_state(|state| state.mode.clone())
}

/// The data folder when portable mode decides where files go: the mode is on
/// and neither `--config-dir` nor `LCMD_CONFIG_DIR` was given.
#[must_use]
pub fn data_dir() -> Option<PathBuf> {
    with_state(|state| match (&state.mode, state.explicit) {
        (Mode::On { data_dir, .. }, false) => Some(data_dir.clone()),
        _ => None,
    })
}

/// Whether files go to the portable folder in this run.
#[must_use]
pub fn is_active() -> bool {
    data_dir().is_some()
}

/// A subfolder of the data folder (`cache/thumbnails`, `temp/open`) when
/// portable mode is active.
#[must_use]
pub fn subdir(relative: &str) -> Option<PathBuf> {
    data_dir().map(|dir| dir.join(relative))
}

/// One line for the diagnostic header and the About dialog's debug
/// information (no paths of the user's files; the folder is the program's).
#[must_use]
pub fn status_line() -> String {
    with_state(|state| match (&state.mode, state.explicit) {
        (Mode::Off, _) => "portable mode: off".to_owned(),
        (Mode::On { .. }, true) => {
            "portable mode: marker found but the configuration folder was given explicitly"
                .to_owned()
        }
        (Mode::On { data_dir, .. }, false) => {
            format!("portable mode: on, data in {}", data_dir.display())
        }
        (Mode::Ignored(IgnoredReason::Flatpak), _) => {
            "portable mode: marker ignored (Flatpak sandbox)".to_owned()
        }
        (Mode::Ignored(IgnoredReason::SystemInstall), _) => {
            "portable mode: marker ignored (system installation)".to_owned()
        }
    })
}

/// The path map of this run, when portable mode is active.
#[must_use]
pub fn path_map() -> Option<PathMap> {
    with_state(|state| match (&state.mode, state.explicit) {
        (Mode::On { program_dir, .. }, false) => Some(PathMap::new(&program_dir.to_string_lossy())),
        _ => None,
    })
}

/// Turns paths into `${portable}` form and back.
///
/// Only a path at the start of the text (or right after a quote, for a
/// command line such as `"E:\tools\ed.exe" %f`) is mapped, and only when it is
/// the program folder or below it (`${portable}`), or, when the program folder
/// is on a drive, any path on that drive (`${portable-drive}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathMap {
    program_dir: String,
    /// Windows paths: letters compare without case.
    windows: bool,
}

impl PathMap {
    /// A map for the program folder `program_dir`; a drive letter in it means
    /// Windows spelling (case-insensitive, `\` or `/`).
    #[must_use]
    pub fn new(program_dir: &str) -> Self {
        let windows = crate::platform::winpath::starts_with_drive(program_dir);
        let trimmed = program_dir.trim_end_matches(['/', '\\']);
        Self {
            program_dir: if trimmed.is_empty() {
                program_dir.to_owned()
            } else {
                trimmed.to_owned()
            },
            windows,
        }
    }

    fn starts_with(&self, text: &str, prefix: &str) -> bool {
        let Some(head) = text.as_bytes().get(..prefix.len()) else {
            return false;
        };
        if self.windows {
            // Letters without case, `/` and `\` alike.
            let fold = |byte: u8| {
                if byte == b'/' {
                    b'\\'
                } else {
                    byte.to_ascii_lowercase()
                }
            };
            head.iter()
                .zip(prefix.as_bytes())
                .all(|(a, b)| fold(*a) == fold(*b))
        } else {
            head == prefix.as_bytes()
        }
    }

    fn is_boundary(&self, rest: &str) -> bool {
        rest.chars().next().is_none_or(|c| {
            c == '/' || (self.windows && c == '\\') || c == '"' || c == '\'' || c.is_whitespace()
        })
    }

    /// Replaces the program folder or its drive at the start of `text`.
    fn collapse_at(&self, text: &str) -> Option<String> {
        if self.starts_with(text, &self.program_dir)
            && self.is_boundary(&text[self.program_dir.len()..])
        {
            return Some(format!(
                "{PROGRAM_PREFIX}{}",
                &text[self.program_dir.len()..]
            ));
        }
        if self.windows {
            let drive = &self.program_dir[..2];
            let rest = text.get(2..)?;
            if self.starts_with(text, drive) && rest.starts_with(['\\', '/']) {
                return Some(format!("{DRIVE_PREFIX}{rest}"));
            }
        }
        None
    }

    /// The stored form of `text`.
    #[must_use]
    pub fn collapse(&self, text: &str) -> String {
        if let Some(done) = self.collapse_at(text) {
            return done;
        }
        for quote in ['"', '\''] {
            if let Some(rest) = text.strip_prefix(quote)
                && let Some(done) = self.collapse_at(rest)
            {
                return format!("{quote}{done}");
            }
        }
        text.to_owned()
    }

    /// The path to use now for the stored `text`.
    #[must_use]
    pub fn expand(&self, text: &str) -> String {
        if !text.contains("${portable") {
            return text.to_owned();
        }
        let mut result = text.to_owned();
        if self.windows {
            result = result.replace(DRIVE_PREFIX, &self.program_dir[..2]);
        }
        result.replace(PROGRAM_PREFIX, &self.program_dir)
    }

    /// Applies `convert` to every setting that holds a path or a command
    /// with one: bookmarks, associations, launch rules, the editor and the
    /// terminal commands.
    fn map_config(config: &mut Config, convert: impl Fn(&str) -> String) {
        for bookmark in &mut config.places.bookmarks {
            bookmark.location = convert(&bookmark.location);
        }
        for association in &mut config.associations {
            association.command = convert(&association.command);
        }
        for rule in &mut config.programs.rules {
            rule.command = convert(&rule.command);
        }
        for plugin in &mut config.plugins.trusted {
            plugin.folder = convert(&plugin.folder);
        }
        config.general.editor_cmd = convert(&config.general.editor_cmd);
        config.terminal.command = convert(&config.terminal.command);
        config.terminal.external_command = convert(&config.terminal.external_command);
        config.terminal.shell = convert(&config.terminal.shell);
    }

    /// Expands the stored paths of a configuration that was just read.
    pub fn expand_config(&self, config: &mut Config) {
        Self::map_config(config, |text| self.expand(text));
    }

    /// Collapses the paths of a configuration about to be written.
    pub fn collapse_config(&self, config: &mut Config) {
        Self::map_config(config, |text| self.collapse(text));
    }
}

/// Test support: sets the process state directly.
#[doc(hidden)]
pub fn set_for_tests(mode: Mode, explicit: bool) {
    with_state(|state| {
        state.mode = mode;
        state.explicit = explicit;
    });
}

/// Tests that change the process state hold this, so that they do not
/// overlap.
#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    fn portable_folder() -> (tempfile::TempDir, Probe) {
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("lcmd");
        std::fs::write(&exe, "").unwrap();
        let probe = Probe {
            exe: Some(exe),
            ..Probe::default()
        };
        (root, probe)
    }

    #[test]
    fn no_marker_means_off_and_the_folder_switches_it_on() {
        let (root, probe) = portable_folder();
        assert_eq!(detect(&probe), Mode::Off);
        std::fs::create_dir(root.path().join(DATA_DIR_NAME)).unwrap();
        let program_dir = canonical(root.path());
        assert_eq!(
            detect(&probe),
            Mode::On {
                data_dir: program_dir.join(DATA_DIR_NAME),
                program_dir,
            }
        );
    }

    #[test]
    fn the_marker_above_a_bin_folder_counts() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("bin")).unwrap();
        std::fs::write(root.path().join("bin/lcmd.exe"), "").unwrap();
        let probe = Probe {
            exe: Some(root.path().join("bin/lcmd.exe")),
            ..Probe::default()
        };
        assert_eq!(detect(&probe), Mode::Off);
        std::fs::create_dir(root.path().join(DATA_DIR_NAME)).unwrap();
        let top = canonical(root.path());
        assert_eq!(
            detect(&probe),
            Mode::On {
                data_dir: top.join(DATA_DIR_NAME),
                program_dir: top,
            }
        );
    }

    #[test]
    fn the_windows_verbatim_prefix_is_dropped_from_the_program_folder() {
        let map = PathMap::new(r"E:\Apps\lcmd");
        // What `canonicalize` returns on Windows must not reach the map.
        assert_eq!(
            crate::platform::winpath::normalize(r"\\?\E:\Apps\lcmd\bin"),
            r"E:\Apps\lcmd\bin"
        );
        assert_eq!(map.collapse(r"E:\Apps\lcmd\bin"), r"${portable}\bin");
    }

    #[test]
    fn a_file_named_like_the_marker_does_not_count() {
        let (root, probe) = portable_folder();
        std::fs::write(root.path().join(DATA_DIR_NAME), "").unwrap();
        assert_eq!(detect(&probe), Mode::Off);
    }

    #[test]
    fn the_marker_is_found_through_a_symlink_to_the_executable() {
        let (root, mut probe) = portable_folder();
        std::fs::create_dir(root.path().join(DATA_DIR_NAME)).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            let link = elsewhere.path().join("lcmd");
            std::os::unix::fs::symlink(root.path().join("lcmd"), &link).unwrap();
            probe.exe = Some(link);
            assert!(matches!(detect(&probe), Mode::On { .. }));
        }
        #[cfg(not(unix))]
        {
            let _ = (&elsewhere, &mut probe);
        }
    }

    #[test]
    fn an_appimage_uses_the_folder_of_the_image_not_the_mount_point() {
        let (root, mut probe) = portable_folder();
        let mount = tempfile::tempdir().unwrap();
        std::fs::write(mount.path().join("lcmd"), "").unwrap();
        std::fs::create_dir(mount.path().join(DATA_DIR_NAME)).unwrap();
        probe.exe = Some(mount.path().join("lcmd"));
        // There is no such file, so its path is not resolved (Windows may give the
        // temporary folder a short name).
        let beside = canonical(root.path());
        probe.appimage = Some(beside.join("lcmd.AppImage"));
        // A marker in the mount point does not count, one beside the image does.
        assert_eq!(detect(&probe), Mode::Off);
        std::fs::create_dir(root.path().join(DATA_DIR_NAME)).unwrap();
        let Mode::On { data_dir, .. } = detect(&probe) else {
            panic!("the marker beside the image is used");
        };
        assert_eq!(data_dir, beside.join(DATA_DIR_NAME));
    }

    #[test]
    fn flatpak_and_system_installations_ignore_the_marker() {
        let (root, mut probe) = portable_folder();
        std::fs::create_dir(root.path().join(DATA_DIR_NAME)).unwrap();
        probe.flatpak = true;
        assert_eq!(detect(&probe), Mode::Ignored(IgnoredReason::Flatpak));
        probe.flatpak = false;
        probe.system_prefixes = vec![root.path().to_path_buf()];
        assert_eq!(detect(&probe), Mode::Ignored(IgnoredReason::SystemInstall));
        // An AppImage inside such a folder is still portable.
        probe.appimage = Some(root.path().join("lcmd.AppImage"));
        assert!(matches!(detect(&probe), Mode::On { .. }));
    }

    #[test]
    fn the_order_is_option_variable_marker_default() {
        let path = |text: &str| Some(PathBuf::from(text));
        let default = || path("/default");
        let a = Path::new("/option");
        let b = Path::new("/variable");
        let c = Path::new("/marker");
        assert_eq!(
            resolve_order(Some(a), Some(b), Some(c), default),
            path("/option")
        );
        assert_eq!(
            resolve_order(None, Some(b), Some(c), default),
            path("/variable")
        );
        assert_eq!(resolve_order(None, None, Some(c), default), path("/marker"));
        assert_eq!(resolve_order(None, None, None, default), path("/default"));
    }

    #[test]
    fn the_process_state_follows_init_and_explicit_folders() {
        let _lock = TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (root, probe) = portable_folder();
        std::fs::create_dir(root.path().join(DATA_DIR_NAME)).unwrap();
        let mode = detect(&probe);
        set_for_tests(mode.clone(), false);
        assert!(is_active());
        assert!(subdir("cache").unwrap().ends_with("lcmd-data/cache"));
        assert!(status_line().starts_with("portable mode: on"));
        assert!(path_map().is_some());
        set_for_tests(mode, true);
        assert!(!is_active());
        assert!(status_line().contains("given explicitly"));
        set_for_tests(Mode::Ignored(IgnoredReason::Flatpak), false);
        assert!(status_line().contains("Flatpak"));
        set_for_tests(Mode::Off, false);
        assert_eq!(data_dir(), None);
    }

    #[test]
    fn windows_paths_map_with_any_drive_letter() {
        let map = PathMap::new(r"E:\Apps\lcmd");
        assert_eq!(
            map.collapse(r"E:\Apps\lcmd\tools\ed.exe"),
            r"${portable}\tools\ed.exe"
        );
        assert_eq!(map.collapse(r"e:/apps/LCMD/x"), "${portable}/x");
        assert_eq!(map.collapse(r"E:\Music"), r"${portable-drive}\Music");
        assert_eq!(map.collapse(r"D:\Music"), r"D:\Music");
        assert_eq!(
            map.collapse(r"E:\Apps\lcmdx"),
            r"${portable-drive}\Apps\lcmdx"
        );
        assert_eq!(
            map.collapse(r#""E:\Apps\lcmd\ed.exe" %f"#),
            r#""${portable}\ed.exe" %f"#
        );
        // Another stick, another letter.
        let moved = PathMap::new(r"G:\Apps\lcmd");
        assert_eq!(
            moved.expand(r"${portable}\tools\ed.exe"),
            r"G:\Apps\lcmd\tools\ed.exe"
        );
        assert_eq!(moved.expand(r"${portable-drive}\Music"), r"G:\Music");
    }

    #[test]
    fn unix_paths_map_below_the_program_folder_only() {
        let map = PathMap::new("/media/usb/lcmd/");
        assert_eq!(map.collapse("/media/usb/lcmd/bin/ed"), "${portable}/bin/ed");
        assert_eq!(map.collapse("/media/usb/lcmd"), "${portable}");
        assert_eq!(map.collapse("/media/usb/lcmd2/bin"), "/media/usb/lcmd2/bin");
        assert_eq!(map.collapse("/media/usb/music"), "/media/usb/music");
        assert_eq!(map.collapse("vim"), "vim");
        assert_eq!(map.collapse(""), "");
        assert_eq!(map.expand("${portable}/bin/ed"), "/media/usb/lcmd/bin/ed");
        let moved = PathMap::new("/run/media/me/STICK/lcmd");
        assert_eq!(
            moved.expand("${portable}/bin/ed"),
            "/run/media/me/STICK/lcmd/bin/ed"
        );
    }

    #[test]
    fn the_settings_with_paths_are_mapped_both_ways() {
        let map = PathMap::new(r"E:\Apps\lcmd");
        let mut config = Config::default();
        config.places.bookmarks.push(crate::BookmarkConfig {
            location: r"E:\Docs".to_owned(),
            label: String::new(),
        });
        config.general.editor_cmd = r"E:\Apps\lcmd\tools\ed.exe".to_owned();
        config.terminal.command = "wt".to_owned();
        let original = config.clone();
        map.collapse_config(&mut config);
        assert_eq!(
            config.places.bookmarks[0].location,
            r"${portable-drive}\Docs"
        );
        assert_eq!(config.general.editor_cmd, r"${portable}\tools\ed.exe");
        assert_eq!(config.terminal.command, "wt");
        PathMap::new(r"E:\Apps\lcmd").expand_config(&mut config);
        assert_eq!(config, original);
    }

    #[test]
    fn collapse_then_expand_returns_the_text() {
        for text in [
            r"E:\Apps\lcmd\a b\c.exe",
            r#""E:\Apps\lcmd\a.exe" --x"#,
            r"E:\other",
            r"D:\other",
            "plain",
            "",
        ] {
            let map = PathMap::new(r"E:\Apps\lcmd");
            assert_eq!(map.expand(&map.collapse(text)), text, "{text}");
        }
    }
}
