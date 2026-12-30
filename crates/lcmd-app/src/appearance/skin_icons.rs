//! The icons of a skin, written as icon themes of their own where the toolkit
//! finds them: one for the interface and one for the files, which differ in
//! the theme they fall back on.

use std::cell::RefCell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use lcmd_core::appearance::skin::Loaded;

use crate::i18n::{Fill, gettext};

/// The names of the themes in use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Themes {
    pub interface: String,
    pub files: String,
}

thread_local! {
    /// The folder of the themes in use, to remove it.
    static WRITTEN: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// Where this process writes themes; other processes have their own.
pub(super) fn root() -> PathBuf {
    process_folder("skin-icons")
}

/// A folder of this process for the `kind` of files it writes for the toolkit.
/// In portable mode it is inside the process's folder in the data folder, so
/// that nothing is left on the computer, and a later start removes what a run
/// that did not end left there.
pub(super) fn process_folder(kind: &str) -> PathBuf {
    match lcmd_core::open_temp::portable_root() {
        Some(root) => root.join(kind),
        None => glib::user_runtime_dir().join(format!("lcmd-{kind}-{}", std::process::id())),
    }
}

fn icon_theme() -> Option<gtk::IconTheme> {
    Some(gtk::IconTheme::for_display(&gtk::gdk::Display::default()?))
}

/// Makes the icons of `loaded` the only ones of a skin the display knows, and
/// returns their themes; none without icons or with `hidden`. `system` is the
/// desktop's icon theme.
pub(super) fn install(
    loaded: &Loaded,
    hidden: bool,
    system: &str,
    messages: &mut Vec<String>,
) -> Option<Themes> {
    if hidden || loaded.icons.is_empty() {
        replace(None);
        return None;
    }
    let installed = |name: &Option<String>| {
        name.clone()
            .filter(|name| crate::appearance::theming::is_installed(name))
            .unwrap_or_else(|| system.to_owned())
    };
    let interface = installed(&loaded.skin.icon_themes.interface);
    let files = installed(&loaded.skin.icon_themes.files);
    let mut hasher = DefaultHasher::new();
    for file in &loaded.icons.files {
        (&file.dir, &file.name, &file.data).hash(&mut hasher);
    }
    loaded.icons.index("").hash(&mut hasher);
    (&interface, &files).hash(&mut hasher);
    let hash = hasher.finish();
    let interface_theme = format!("lcmd-skin-{hash:016x}-ui");
    // One theme serves both where they fall back on the same one: its files
    // are then written once.
    let files_theme = if files == interface {
        interface_theme.clone()
    } else {
        format!("lcmd-skin-{hash:016x}-files")
    };
    let themes = Themes {
        interface: interface_theme,
        files: files_theme,
    };
    let folder = root().join(format!("{hash:016x}"));
    if !folder.join(&themes.files).join("index.theme").is_file()
        && let Err(error) = loaded
            .icons
            .write(&folder, &themes.interface, &interface)
            .and_then(|()| {
                if themes.files == themes.interface {
                    Ok(())
                } else {
                    loaded.icons.write(&folder, &themes.files, &files)
                }
            })
    {
        messages.push(
            // Translators: {reason} is why the icons could not be written.
            gettext("The icons of the skin cannot be used: {reason}.").fill(&[("reason", &error)]),
        );
        replace(None);
        return None;
    }
    replace(Some(folder));
    Some(themes)
}

/// Puts `folder` into the search path instead of the one written before.
fn replace(folder: Option<PathBuf>) {
    let old = WRITTEN.with(|written| written.replace(folder.clone()));
    if old == folder {
        return;
    }
    if let Some(theme) = icon_theme() {
        let mut path = without(theme.search_path(), &root());
        path.extend(folder);
        let path: Vec<&Path> = path.iter().map(PathBuf::as_path).collect();
        theme.set_search_path(&path);
    }
    if let Some(old) = old {
        let _ = std::fs::remove_dir_all(old);
    }
}

/// `path` without the folders below `root`.
pub(super) fn without(path: Vec<PathBuf>, root: &Path) -> Vec<PathBuf> {
    path.into_iter()
        .filter(|folder| !folder.starts_with(root))
        .collect()
}

/// Removes everything this process wrote.
pub(super) fn remove() {
    let _ = std::fs::remove_dir_all(root());
}

/// Removes the folders ([`process_folder`]) that earlier runs left in the
/// user's runtime folder, which on Windows is the internet cache: nothing else
/// empties it. In portable mode there are none; the data folder is cleaned with
/// the other temporary files.
#[cfg(windows)]
pub(crate) fn remove_left_folders() {
    use lcmd_core::open_temp::{self, Liveness};

    if lcmd_core::portable::is_active() {
        return;
    }
    remove_left(&glib::user_runtime_dir(), std::process::id(), |pid| {
        open_temp::liveness(pid) != Liveness::NotRunning
    });
}

/// Removes from `base` the folders of the processes that no longer run, never
/// one of `own` and never a link or anything a link leads to.
#[cfg(any(windows, test))]
fn remove_left(base: &Path, own: u32, may_run: impl Fn(u32) -> bool) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(folder_process) else {
            continue;
        };
        // The type of the entry itself: a link or a junction is not a folder.
        if pid != own && entry.file_type().is_ok_and(|kind| kind.is_dir()) && !may_run(pid) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// The process whose folder is called exactly `name`.
#[cfg(any(windows, test))]
fn folder_process(name: &str) -> Option<u32> {
    let number = ["lcmd-skin-icons-", "lcmd-icon-aliases-"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))?;
    // Only as a process writes its number: no sign, no leading zero.
    number
        .parse()
        .ok()
        .filter(|pid: &u32| pid.to_string() == number)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_folders_of_ended_runs_are_removed() {
        let temp = std::env::temp_dir().join(format!("lcmd-left-{}", std::process::id()));
        let base = temp.join("runtime");
        let kept_target = temp.join("elsewhere");
        let kept = [
            "lcmd-skin-icons-1",
            "lcmd-skin-icons-2",
            "lcmd-skin-icons-03",
            "lcmd-skin-icons-+3",
            "lcmd-skin-icons-3-old",
            "lcmd-skin-icons-",
            "lcmd-open-3",
            "other",
        ];
        let removed = ["lcmd-skin-icons-3", "lcmd-icon-aliases-4"];
        for name in kept.iter().chain(&removed) {
            std::fs::create_dir_all(base.join(name).join("theme")).unwrap();
        }
        std::fs::write(base.join("lcmd-skin-icons-5"), "a file").unwrap();
        std::fs::create_dir_all(&kept_target).unwrap();
        std::fs::write(kept_target.join("file"), "x").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&kept_target, base.join("lcmd-skin-icons-6")).unwrap();
            std::os::unix::fs::symlink(&kept_target, base.join(removed[0]).join("link")).unwrap();
        }
        #[cfg(windows)]
        for link in [
            base.join("lcmd-skin-icons-6"),
            base.join(removed[0]).join("link"),
        ] {
            let status = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(link)
                .arg(&kept_target)
                .status()
                .unwrap();
            assert!(status.success());
        }

        // Process 1 is this one, process 2 runs, the others have ended.
        remove_left(&base, 1, |pid| pid == 2);

        for name in kept {
            assert!(base.join(name).is_dir(), "{name}");
        }
        for name in removed {
            assert!(!base.join(name).exists(), "{name}");
        }
        assert!(base.join("lcmd-skin-icons-5").is_file());
        assert!(base.join("lcmd-skin-icons-6").symlink_metadata().is_ok());
        assert!(kept_target.join("file").is_file(), "no link is followed");
        std::fs::remove_dir_all(temp).unwrap();
    }
}
