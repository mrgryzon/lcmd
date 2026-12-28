//! Interface icons the interface theme lacks, under another name it has.
//!
//! Without this, GTK takes the theme's full-colour icon of the name without
//! `-symbolic`, or a symbolic one of another theme, which looks bolder beside
//! the rest: KDE's Breeze lacks `view-list-symbolic` but draws the same as
//! `view-list-details-symbolic`. For each interface icon the theme lacks, the
//! file of the first name of [`ALIASES`] it has is written under our name into
//! a folder of the search path, below the name of the theme the file is from,
//! so that GTK reads it as part of that theme. Where no name fits and GTK
//! would take a full-colour icon, which ignores the text colour, Adwaita's
//! symbolic one is written instead. Nothing is written for a theme that has
//! the icons, nor for what Adwaita itself draws.

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use gtk::prelude::*;

use super::desktop::ICON_RESOURCE_PATH;
use super::kept_icons::INTERFACE;

/// Our interface icons, and the names to try in order for a theme that lacks
/// one. All are symbolic icons: the `-symbolic` suffix is left out. (The names
/// are those of Breeze 6; any theme that has one gets it.)
const ALIASES: &[(&str, &[&str])] = &[
    (
        "application-x-executable-symbolic",
        &["run-build", "system-run"],
    ),
    (
        "chat-message-new-symbolic",
        &["message-new", "mail-message-new"],
    ),
    ("dialog-error-symbolic", &["error"]),
    ("dialog-password-symbolic", &["lock", "object-locked"]),
    ("dialog-question-symbolic", &["question", "help-whatsthis"]),
    (
        "dialog-warning-symbolic",
        &["messagebox_warning", "emblem-important"],
    ),
    ("list-drag-handle-symbolic", &["drag-handle", "handle-sort"]),
    ("package-x-generic-symbolic", &["package"]),
    (
        "preferences-desktop-keyboard-shortcuts-symbolic",
        &[
            "configure-shortcuts",
            "preferences-desktop-keyboard-shortcut",
        ],
    ),
    ("selection-mode-symbolic", &["edit-select", "select"]),
    (
        "text-x-generic-symbolic",
        &["view-list-text", "description"],
    ),
    ("text-x-script-symbolic", &["dialog-scripts", "scriptnew"]),
    (
        "view-list-symbolic",
        &["view-list-details", "view-list-text"],
    ),
    (
        "view-reveal-symbolic",
        &["view-visible", "visibility", "password-show-on"],
    ),
];

/// What goes into the theme under one of our names.
#[derive(Debug, PartialEq, Eq)]
enum Choice {
    /// The theme's own file of another name.
    Theme { alias: String, file: PathBuf },
    /// Adwaita's symbolic icon, beside the full-colour file GTK would take.
    Adwaita { beside: PathBuf },
}

/// Decides for `name`. `themed` is the file a theme in use has for exactly that
/// name; `taken` the file GTK takes of the two names given, the second being
/// the full-colour one.
fn choose(
    name: &str,
    themed: impl Fn(&str) -> Option<PathBuf>,
    taken: impl Fn(&str, &str) -> Option<PathBuf>,
) -> Option<Choice> {
    if themed(name).is_some() {
        return None;
    }
    let aliases = ALIASES
        .iter()
        .find(|(ours, _)| *ours == name)
        .map_or(&[][..], |(_, aliases)| *aliases);
    for alias in aliases {
        let alias = format!("{alias}-symbolic");
        if let Some(file) = themed(&alias) {
            return Some(Choice::Theme { alias, file });
        }
    }
    let regular = name.strip_suffix("-symbolic")?;
    let beside = taken(name, regular)?;
    // Another symbolic icon or the "missing" one is not replaced.
    (beside.file_stem()? == regular).then_some(Choice::Adwaita { beside })
}

/// A file to write, relative to the folder put into the search path.
#[derive(Hash)]
struct Written {
    path: PathBuf,
    data: Vec<u8>,
}

/// The theme looked into: a fresh one, without what this module wrote and
/// without the program's own icons.
struct Probe {
    theme: gtk::IconTheme,
    path: Vec<PathBuf>,
}

impl Probe {
    fn new(name: &str, path: &[PathBuf]) -> Self {
        let theme = gtk::IconTheme::new();
        let folders: Vec<&Path> = path.iter().map(PathBuf::as_path).collect();
        theme.set_search_path(&folders);
        theme.set_theme_name(Some(name));
        Self {
            theme,
            path: path.to_vec(),
        }
    }

    /// The folder of a theme that `file` is in, relative to the search path:
    /// the theme and a folder of it.
    fn theme_folder(&self, file: &Path) -> Option<PathBuf> {
        self.path.iter().find_map(|base| {
            let folder = file.strip_prefix(base).ok()?.parent()?;
            (folder.components().count() >= 2).then(|| folder.to_path_buf())
        })
    }

    fn is_adwaita(&self, file: &Path) -> bool {
        self.theme_folder(file).is_some_and(|folder| {
            folder.starts_with("Adwaita") || folder.starts_with("AdwaitaLegacy")
        })
    }

    /// The file GTK takes for `name` or else `fallback`, when it is one of a
    /// theme's folders (not of the program or of GTK).
    fn file(&self, name: &str, fallback: Option<&str>) -> Option<PathBuf> {
        let fallbacks: Vec<&str> = fallback.into_iter().collect();
        let file = self
            .theme
            .lookup_icon(
                name,
                &fallbacks,
                16,
                1,
                gtk::TextDirection::None,
                gtk::IconLookupFlags::empty(),
            )
            .file()?
            .path()?;
        self.theme_folder(&file)?;
        Some(file)
    }

    /// The file a theme has for exactly `name`.
    fn themed(&self, name: &str) -> Option<PathBuf> {
        if !self.theme.has_icon(name) {
            return None;
        }
        self.file(name, None)
    }
}

/// `file`, the icon `from`, written as `name` into its own theme folder.
fn renamed(probe: &Probe, file: &Path, from: &str, name: &str) -> Option<Written> {
    let extension = file.file_name()?.to_str()?.strip_prefix(from)?;
    Some(Written {
        path: probe.theme_folder(file)?.join(format!("{name}{extension}")),
        data: std::fs::read(file).ok()?,
    })
}

/// Adwaita's symbolic icon `name`: the program's copy, else the installed one.
fn adwaita(name: &str, installed: &Probe) -> Option<Vec<u8>> {
    let resource = format!("{ICON_RESOURCE_PATH}/scalable/actions/{name}.svg");
    if let Ok(data) = gio::resources_lookup_data(&resource, gio::ResourceLookupFlags::NONE) {
        return Some(data.to_vec());
    }
    let file = installed.themed(name)?;
    (file.extension()? == "svg").then(|| std::fs::read(file).ok())?
}

/// What the theme `theme` found along `path` needs.
fn plan(theme: &str, path: &[PathBuf]) -> Vec<Written> {
    let probe = Probe::new(theme, path);
    let installed = Probe::new("Adwaita", path);
    let mut written = Vec::new();
    for name in INTERFACE {
        let choice = choose(
            name,
            |name| probe.themed(name),
            // What Adwaita draws for a name it lacks stays as it is.
            |name, regular| {
                probe
                    .file(name, Some(regular))
                    .filter(|file| !probe.is_adwaita(file))
            },
        );
        match choice {
            Some(Choice::Theme { alias, file }) => {
                written.extend(renamed(&probe, &file, &alias, name));
                // The one for right-to-left languages, where there is one.
                let mirrored = format!("{alias}-rtl");
                if let Some(file) = probe.themed(&mirrored) {
                    written.extend(renamed(&probe, &file, &mirrored, &format!("{name}-rtl")));
                }
            }
            Some(Choice::Adwaita { beside }) => {
                if let (Some(folder), Some(data)) =
                    (probe.theme_folder(&beside), adwaita(name, &installed))
                {
                    written.push(Written {
                        path: folder.join(format!("{name}.svg")),
                        data,
                    });
                }
            }
            None => {}
        }
    }
    written
}

/// Where this process writes; other processes have their own.
fn root() -> PathBuf {
    super::skin_icons::process_folder("icon-aliases")
}

/// An icon search path without the folder written here.
pub(super) fn without(path: Vec<PathBuf>) -> Vec<PathBuf> {
    super::skin_icons::without(path, &root())
}

#[derive(Default)]
struct State {
    /// The theme and search path looked at last.
    seen: Option<(String, Vec<PathBuf>)>,
    /// The folder in the search path.
    folder: Option<PathBuf>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Looks the interface theme over now and whenever it changes. Safe to call
/// more than once; needs a display.
pub(crate) fn install() {
    thread_local! {
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
    }
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    if INSTALLED.replace(true) {
        return;
    }
    let theme = gtk::IconTheme::for_display(&display);
    theme.connect_changed(update);
    update(&theme);
}

/// Writes what the theme of `display` lacks and puts it into its search path.
fn update(display: &gtk::IconTheme) {
    let name = display.theme_name().to_string();
    let path = without(display.search_path());
    let seen = Some((name.clone(), path.clone()));
    let old = STATE.with_borrow_mut(|state| {
        (state.seen != seen).then(|| {
            state.seen = seen;
            state.folder.clone()
        })
    });
    // Also ends the round that changing the search path below starts.
    let Some(old) = old else {
        return;
    };
    let written = plan(&name, &path);
    let folder = (!written.is_empty()).then(|| {
        let mut hasher = DefaultHasher::new();
        written.hash(&mut hasher);
        root().join(format!("{:016x}", hasher.finish()))
    });
    if folder == old {
        return;
    }
    let folder = folder.filter(|folder| match write(folder, &written) {
        Ok(()) => true,
        Err(error) => {
            glib::g_warning!("lcmd", "cannot write interface icons: {error}");
            false
        }
    });
    STATE.with_borrow_mut(|state| state.folder.clone_from(&folder));
    let mut search = path;
    search.extend(folder);
    let search: Vec<&Path> = search.iter().map(PathBuf::as_path).collect();
    display.set_search_path(&search);
    if let Some(old) = old {
        let _ = std::fs::remove_dir_all(old);
    }
}

fn write(folder: &Path, written: &[Written]) -> std::io::Result<()> {
    for file in written {
        let path = folder.join(&file.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, &file.data)?;
    }
    Ok(())
}

/// The folder in the search path now.
#[cfg(test)]
pub(crate) fn folder() -> Option<PathBuf> {
    STATE.with_borrow(|state| state.folder.clone())
}

/// Removes everything this process wrote.
pub(super) fn remove() {
    let _ = std::fs::remove_dir_all(root());
}

#[cfg(test)]
#[path = "tests/icon_aliases_tests.rs"]
mod tests;
