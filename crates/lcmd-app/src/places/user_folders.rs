//! The user's folders in Places (Documents, Downloads, …): their names and
//! icons, and which of them exist.
//!
//! A folder may be on a server that does not answer, so the main thread never
//! asks the file system about one: each is asked on a thread of its own and
//! the last answer is kept for the next time Places opens.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use lcmd_core::{BasicPlatform, PlatformServices, UserDirs, n_};

use crate::i18n::gettext;

/// One of the user's folders, as Places lists it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UserFolder {
    pub(crate) name: String,
    pub(crate) icon: &'static str,
    pub(crate) path: PathBuf,
}

/// The folders of `dirs` to list: without the home folder, which the system
/// names for a folder it does not have, and each path once.
pub(crate) fn user_folders(dirs: &UserDirs) -> Vec<UserFolder> {
    let mut folders = Vec::<UserFolder>::new();
    for (title, icon, path) in [
        (n_!("Desktop"), "user-desktop-symbolic", &dirs.desktop),
        (
            n_!("Documents"),
            "folder-documents-symbolic",
            &dirs.documents,
        ),
        (
            n_!("Downloads"),
            "folder-download-symbolic",
            &dirs.downloads,
        ),
        (n_!("Music"), "folder-music-symbolic", &dirs.music),
        (n_!("Pictures"), "folder-pictures-symbolic", &dirs.pictures),
        (n_!("Public"), "folder-publicshare-symbolic", &dirs.public),
        (
            n_!("Templates"),
            "folder-templates-symbolic",
            &dirs.templates,
        ),
        (n_!("Videos"), "folder-videos-symbolic", &dirs.videos),
    ] {
        let Some(path) = path else { continue };
        let listed = |other: &Path| folders.iter().any(|folder| folder.path == other);
        if dirs.home.as_deref() == Some(path) || listed(path) {
            continue;
        }
        folders.push(UserFolder {
            name: system_name(path).unwrap_or_else(|| gettext(title)),
            icon,
            path: path.clone(),
        });
    }
    folders
}

/// The name the file manager of the desktop shows: the folder's own, which is
/// in the language the system made it in. `None` on Windows, where the folders
/// have English names on disk and Explorer shows translated ones.
fn system_name(path: &Path) -> Option<String> {
    if cfg!(windows) {
        return None;
    }
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

#[derive(Clone, Copy, Default)]
struct Answer {
    exists: Option<bool>,
    asking: bool,
}

static ANSWERS: LazyLock<Mutex<HashMap<PathBuf, Answer>>> = LazyLock::new(Mutex::default);

fn answers() -> MutexGuard<'static, HashMap<PathBuf, Answer>> {
    ANSWERS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Asks whether each of `paths` is a folder, on threads of their own. One that
/// is still being asked about is not asked again.
pub(crate) fn check(paths: impl IntoIterator<Item = PathBuf>) {
    for path in paths {
        {
            let mut answers = answers();
            let answer = answers.entry(path.clone()).or_default();
            if answer.asking {
                continue;
            }
            answer.asking = true;
        }
        let asked = path.clone();
        let spawned = std::thread::Builder::new()
            .name("lcmd-folder".to_owned())
            .spawn(move || {
                let exists = asked.is_dir();
                answers().insert(
                    asked,
                    Answer {
                        exists: Some(exists),
                        asking: false,
                    },
                );
            });
        if spawned.is_err() {
            answers().remove(&path);
        }
    }
}

/// Whether the last answer about `path` was that there is no such folder. A
/// folder not asked about yet, or not answering, is not missing.
pub(crate) fn missing(path: &Path) -> bool {
    answers()
        .get(path)
        .is_some_and(|answer| answer.exists == Some(false))
}

/// Whether an answer about `path` is still awaited.
pub(crate) fn asking(path: &Path) -> bool {
    answers().get(path).is_some_and(|answer| answer.asking)
}

/// Asks about the user's folders ahead, so that the first Places popup knows.
pub(crate) fn prime() {
    check(
        user_folders(&BasicPlatform.user_dirs())
            .into_iter()
            .map(|folder| folder.path),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::patience::PATIENCE;

    #[test]
    fn the_home_folder_and_a_repeated_path_are_left_out() {
        let dirs = UserDirs {
            home: Some("/home/u".into()),
            desktop: Some("/home/u".into()),
            documents: Some("/home/u/Dokumente".into()),
            downloads: Some("/home/u/Dokumente".into()),
            pictures: Some("/home/u/Bilder".into()),
            ..UserDirs::default()
        };
        let folders = user_folders(&dirs);
        let listed: Vec<_> = folders
            .iter()
            .map(|folder| (folder.name.as_str(), folder.icon))
            .collect();
        let names = if cfg!(windows) {
            ["Documents", "Pictures"]
        } else {
            ["Dokumente", "Bilder"]
        };
        assert_eq!(
            listed,
            [
                (names[0], "folder-documents-symbolic"),
                (names[1], "folder-pictures-symbolic")
            ]
        );
    }

    #[test]
    fn only_an_answer_makes_a_folder_missing() {
        let directory = std::env::temp_dir().join(format!("lcmd-folders-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let gone = directory.join("gone");
        assert!(!missing(&gone), "not asked yet");
        check([gone.clone(), directory.clone()]);
        let deadline = std::time::Instant::now() + PATIENCE;
        while asking(&gone) || asking(&directory) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(missing(&gone));
        assert!(!missing(&directory));
        std::fs::remove_dir_all(directory).unwrap();
    }
}
