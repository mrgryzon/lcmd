//! The look of the desktop lcmd runs in: KDE Plasma, `DankMaterialShell` and
//! Windows.
//!
//! Which one applies is decided from an injected [`Environment`], and each
//! source is read by a pure function of the contents of its files ([`dms`],
//! [`kde`]). Windows' values come from the registry, read through an injected
//! [`windows::Registry`] ([`windows`]). GNOME needs nothing: libadwaita
//! follows it by itself.
//!
//! In the Flatpak the files are read from the real home (the folders Flatpak
//! names in `HOST_XDG_*`, else the usual ones), not from the sandbox's XDG
//! folders.

pub mod dms;
pub mod kde;
pub mod windows;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::load::read;
use super::{DesktopLook, Skin};

/// The largest colour file of `DankMaterialShell` that is read.
const MAX_JSON_BYTES: u64 = 256 * 1024;
/// The largest of its typography file and of `layout.kdl`.
const MAX_SMALL_BYTES: u64 = 64 * 1024;
/// The largest `kdeglobals` or color scheme that is read.
const MAX_INI_BYTES: u64 = 1024 * 1024;

/// The cache folders of `DankMaterialShell`, the current one first: before
/// version 2.0 it was named after the shell.
const CACHE_FOLDERS: [&str; 2] = ["dms", "DankMaterialShell"];
/// The name before the process id in its socket: the current one, and the one
/// of the versions before 2.0.
const SOCKET_NAMES: [&str; 2] = ["dms-", "danklinux-"];
/// Compositors `DankMaterialShell` runs on. In the Flatpak, where its socket
/// cannot be seen, one of these stands for "the shell may run".
const COMPOSITORS: [&str; 7] = [
    "niri", "hyprland", "sway", "labwc", "mango", "scroll", "miracle",
];

/// A desktop whose look is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Desktop {
    Plasma,
    DankMaterialShell,
    Windows,
}

/// What a source is read from, to watch for changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Watched {
    /// A file, which may not exist yet.
    File(PathBuf),
    /// The folder where the shell's socket appears.
    Sockets(PathBuf),
    /// Nothing that can be watched: read again when the program is looked at
    /// again, or the system says that its style changed.
    Activation,
}

impl Watched {
    /// Whether a change of `path` (a file or folder) may change what is read.
    pub fn concerns(&self, path: &Path) -> bool {
        match self {
            // The file itself, or a folder on the way to it.
            Self::File(file) => file.starts_with(path),
            Self::Sockets(folder) => {
                folder.starts_with(path)
                    || (path.parent() == Some(folder)
                        && path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| socket_pid(name).is_some()))
            }
            Self::Activation => false,
        }
    }
}

/// The look of the desktop, as far as there is one to take over.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    pub skin: Option<Skin>,
    /// Where among the program's resources the icons of the desktop are, as
    /// the `icons/` folder of a built-in skin.
    pub icons: Option<&'static str>,
    /// What is followed.
    pub source: Option<Desktop>,
    pub messages: Vec<String>,
    pub watch: Vec<Watched>,
}

/// The facts about the session that decide what is read and where.
#[derive(Clone, Debug, Default)]
pub struct Environment {
    /// `XDG_CURRENT_DESKTOP`: names separated by colons.
    pub current_desktop: String,
    pub config_home: PathBuf,
    pub cache_home: PathBuf,
    pub data_home: PathBuf,
    /// The system's configuration folders, the most important first.
    pub config_dirs: Vec<PathBuf>,
    pub data_dirs: Vec<PathBuf>,
    pub runtime_dir: Option<PathBuf>,
    pub flatpak: bool,
    /// `/proc`, to tell the socket of a shell that is gone.
    pub proc_dir: Option<PathBuf>,
    /// Windows' registry; `None` on other systems.
    pub registry: Option<Arc<dyn windows::Registry>>,
}

impl Environment {
    /// The environment given by the variables `var`.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>, flatpak: bool) -> Self {
        let var = |name: &str| var(name).filter(|value| !value.is_empty());
        let home = var("HOME").map(PathBuf::from).unwrap_or_default();
        // A relative XDG folder is ignored, as the specification says.
        let folder = |name: &str, default: &str| {
            var(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| home.join(default))
        };
        let list = |name: &str, default: &str| -> Vec<PathBuf> {
            var(name)
                .unwrap_or_else(|| default.to_owned())
                .split(':')
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .take(16)
                .collect()
        };
        // In the Flatpak `XDG_CONFIG_HOME` and the like are the sandbox's;
        // the system folders are the runtime's, not the host's.
        let prefix = if flatpak { "HOST_" } else { "" };
        Self {
            current_desktop: var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
            config_home: folder(&format!("{prefix}XDG_CONFIG_HOME"), ".config"),
            cache_home: folder(&format!("{prefix}XDG_CACHE_HOME"), ".cache"),
            data_home: folder(&format!("{prefix}XDG_DATA_HOME"), ".local/share"),
            config_dirs: if flatpak {
                Vec::new()
            } else {
                list("XDG_CONFIG_DIRS", "/etc/xdg")
            },
            data_dirs: if flatpak {
                Vec::new()
            } else {
                list("XDG_DATA_DIRS", "/usr/local/share:/usr/share")
            },
            runtime_dir: var("XDG_RUNTIME_DIR").map(PathBuf::from),
            flatpak,
            proc_dir: cfg!(target_os = "linux").then(|| PathBuf::from("/proc")),
            registry: None,
        }
    }

    /// The environment of this process.
    #[must_use]
    pub fn from_process() -> Self {
        let environment = Self::from_vars(
            |name| std::env::var(name).ok(),
            Path::new("/.flatpak-info").exists(),
        );
        #[cfg(windows)]
        let environment = Self {
            registry: Some(Arc::new(windows::SystemRegistry)),
            ..environment
        };
        environment
    }

    fn names(&self, desktop: &str) -> bool {
        self.current_desktop
            .split(':')
            .any(|name| name.eq_ignore_ascii_case(desktop))
    }

    /// Whether the desktop is one whose look is never read from
    /// `DankMaterialShell`'s files.
    fn is_other_desktop(&self) -> bool {
        self.names("KDE") || self.names("GNOME")
    }

    fn colors_file(&self) -> Option<PathBuf> {
        CACHE_FOLDERS
            .iter()
            .map(|folder| self.cache_home.join(folder).join("dms-colors.json"))
            .find(|file| file.is_file())
    }

    fn shell_runs(&self) -> bool {
        if self.flatpak {
            return COMPOSITORS.iter().any(|name| self.names(name));
        }
        let Some(entries) = self
            .runtime_dir
            .as_deref()
            .and_then(|folder| std::fs::read_dir(folder).ok())
        else {
            return false;
        };
        entries.filter_map(Result::ok).any(|entry| {
            let Some(pid) = entry.file_name().to_str().and_then(socket_pid) else {
                return false;
            };
            entry.file_type().is_ok_and(is_socket)
                && self
                    .proc_dir
                    .as_ref()
                    .is_none_or(|proc| proc.join(pid.to_string()).exists())
        })
    }
}

/// The process id in the name of a socket of the shell.
fn socket_pid(name: &str) -> Option<u32> {
    let rest = SOCKET_NAMES
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))?;
    let digits = rest.strip_suffix(".sock")?;
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

#[cfg(unix)]
fn is_socket(kind: std::fs::FileType) -> bool {
    std::os::unix::fs::FileTypeExt::is_socket(&kind)
}

#[cfg(not(unix))]
fn is_socket(_kind: std::fs::FileType) -> bool {
    false
}

/// The desktop whose look applies, if any.
#[must_use]
pub fn detect(environment: &Environment) -> Option<Desktop> {
    if environment.registry.is_some() {
        return Some(Desktop::Windows);
    }
    if environment.names("KDE") {
        return Some(Desktop::Plasma);
    }
    if environment.is_other_desktop() {
        return None;
    }
    let readable = environment
        .colors_file()
        .is_some_and(|file| std::fs::File::open(file).is_ok());
    (readable && environment.shell_runs()).then_some(Desktop::DankMaterialShell)
}

impl DesktopLook for Environment {
    fn look(&self) -> Look {
        if let Some(registry) = &self.registry {
            return from_registry(registry.as_ref());
        }
        let mut look = match detect(self) {
            Some(Desktop::Plasma) => plasma(self),
            Some(Desktop::DankMaterialShell) => shell(self),
            // Returned above.
            Some(Desktop::Windows) | None => Look::default(),
        };
        // Also watched while the shell is not there, so that it is seen when
        // it appears.
        if !self.is_other_desktop() {
            look.watch = shell_watch(self);
        }
        look
    }
}

fn from_registry(registry: &dyn windows::Registry) -> Look {
    let values = registry.values();
    let skin = windows::skin(&values);
    Look {
        icons: windows::icons(&values),
        source: skin.is_some().then_some(Desktop::Windows),
        skin,
        messages: Vec::new(),
        watch: vec![Watched::Activation],
    }
}

fn shell_watch(environment: &Environment) -> Vec<Watched> {
    let mut watch = Vec::new();
    for folder in CACHE_FOLDERS {
        let folder = environment.cache_home.join(folder);
        watch.push(Watched::File(folder.join("dms-colors.json")));
        watch.push(Watched::File(folder.join("dms-typography.json")));
    }
    if environment.names("niri") {
        watch.push(Watched::File(layout_file(environment)));
    }
    if !environment.flatpak
        && let Some(runtime) = &environment.runtime_dir
    {
        watch.push(Watched::Sockets(runtime.clone()));
    }
    watch
}

fn layout_file(environment: &Environment) -> PathBuf {
    environment.config_home.join("niri/dms/layout.kdl")
}

/// The text of `path`, with a message when it is there and cannot be used.
fn text(path: &Path, limit: u64, messages: &mut Vec<String>) -> Option<String> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    read(path, &name, limit).unwrap_or_else(|message| {
        messages.push(message);
        None
    })
}

fn shell(environment: &Environment) -> Look {
    let mut look = Look {
        source: Some(Desktop::DankMaterialShell),
        ..Look::default()
    };
    let Some(file) = environment.colors_file() else {
        return look;
    };
    let Some(colors) = text(&file, MAX_JSON_BYTES, &mut look.messages) else {
        return look;
    };
    let typography = text(
        &file.with_file_name("dms-typography.json"),
        MAX_SMALL_BYTES,
        &mut look.messages,
    );
    let layout = environment
        .names("niri")
        .then(|| {
            text(
                &layout_file(environment),
                MAX_SMALL_BYTES,
                &mut look.messages,
            )
        })
        .flatten();
    let (skin, messages) = dms::parse(&colors, typography.as_deref(), layout.as_deref());
    look.skin = skin;
    look.messages.extend(messages);
    look
}

fn plasma(environment: &Environment) -> Look {
    let mut look = Look {
        source: Some(Desktop::Plasma),
        ..Look::default()
    };
    // The KConfig cascade, the least important file first. Plasma puts
    // `kdedefaults` (the defaults of the global theme) before the system's.
    let mut files: Vec<PathBuf> = environment
        .config_dirs
        .iter()
        .rev()
        .map(|folder| folder.join("kdeglobals"))
        .collect();
    let defaults = environment.config_home.join("kdedefaults/kdeglobals");
    files.retain(|file| *file != defaults);
    files.push(defaults);
    files.push(environment.config_home.join("kdeglobals"));
    let mut config = kde::Config::default();
    for file in &files {
        if let Some(text) = text(file, MAX_INI_BYTES, &mut look.messages) {
            config.add(&text);
        }
    }
    look.watch = files.into_iter().map(Watched::File).collect();

    let mut scheme = None;
    if let Some(name) = config.missing_scheme() {
        let file = format!("color-schemes/{name}.colors");
        let found = std::iter::once(&environment.data_home)
            .chain(&environment.data_dirs)
            .map(|folder| folder.join(&file))
            .find(|path| path.is_file());
        let path = found.unwrap_or_else(|| environment.data_home.join(&file));
        scheme = text(&path, MAX_INI_BYTES, &mut look.messages);
        look.watch.push(Watched::File(path));
    }
    let (skin, messages) = kde::skin(config, scheme.as_deref());
    look.skin = Some(skin);
    look.messages.extend(messages);
    look
}
