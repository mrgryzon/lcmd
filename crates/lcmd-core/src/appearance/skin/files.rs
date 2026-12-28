//! The files of a skin: a folder, or the resources of a built-in one.

use std::fs;
use std::path::PathBuf;

use super::picture;
use crate::i18n::gettext;

/// The files of the built-in skins, which the app keeps in the program
/// (`GResource`).
pub trait Resources {
    /// The content of the file at `path`.
    fn read(&self, path: &str) -> Option<Vec<u8>>;
    /// The names in the folder at `path`; those of folders end in `/`.
    fn entries(&self, path: &str) -> Vec<String>;
}

/// A program without resources.
pub struct NoResources;

impl Resources for NoResources {
    fn read(&self, _path: &str) -> Option<Vec<u8>> {
        None
    }

    fn entries(&self, _path: &str) -> Vec<String> {
        Vec::new()
    }
}

pub(super) enum Files<'a> {
    /// A custom skin; the folder is canonical.
    Folder(PathBuf),
    Resources(&'a dyn Resources, &'static str),
    Nothing,
}

impl Files<'_> {
    /// The content of the file at the relative path `name`; the error is a
    /// reason to show after the file's name.
    pub fn read(&self, name: &str, limit: u64) -> Result<Vec<u8>, String> {
        let missing = || gettext("it is not a file inside the skin's folder");
        match self {
            Self::Folder(root) => picture::read_inside(root, name, limit),
            Self::Resources(resources, prefix) => resources
                .read(&format!("{prefix}/{name}"))
                .ok_or_else(missing),
            Self::Nothing => Err(missing()),
        }
    }

    /// The names in the folder at `path` (empty: the skin's own) and whether
    /// each is a folder; at most `limit`, in the order of their names.
    pub fn entries(&self, path: &str, limit: usize) -> Vec<(String, bool)> {
        let mut entries: Vec<(String, bool)> = match self {
            Self::Folder(root) => {
                let folder = root.join(path);
                // A link may lead out of the skin.
                let inside = folder
                    .canonicalize()
                    .is_ok_and(|folder| folder.starts_with(root));
                inside
                    .then(|| fs::read_dir(folder).ok())
                    .flatten()
                    .into_iter()
                    .flatten()
                    .filter_map(Result::ok)
                    .take(limit)
                    .filter_map(|entry| {
                        let folder = entry.path().is_dir();
                        Some((entry.file_name().into_string().ok()?, folder))
                    })
                    .collect()
            }
            Self::Resources(resources, prefix) => resources
                .entries(&format!("{prefix}/{path}"))
                .into_iter()
                .take(limit)
                .map(|name| match name.strip_suffix('/') {
                    Some(folder) => (folder.to_owned(), true),
                    None => (name, false),
                })
                .collect(),
            Self::Nothing => Vec::new(),
        };
        entries.sort();
        entries
    }
}
