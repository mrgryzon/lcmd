//! The search criterion "Comment contains".

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::code_page::CodePage;
use crate::config::CommentStorage;
use crate::vfs::CancelToken;
use crate::{LocalVfs, Location};

use super::{DescriptStore, FolderComments, xattr};

/// The most folders whose comments are kept while a search walks.
const CACHE_FOLDERS: usize = 256;

/// Matches the files whose comment contains a text, ignoring case. The
/// `descript.ion` of a folder is read once while the search is in it; an
/// extended attribute is read per file.
#[derive(Clone, Debug)]
pub struct CommentFilter {
    needle: String,
    storage: CommentStorage,
    legacy: CodePage,
    folders: Arc<Mutex<HashMap<PathBuf, Arc<FolderComments>>>>,
}

impl CommentFilter {
    /// A filter for `text`; `None` when it is blank (no criterion).
    #[must_use]
    pub fn new(text: &str, storage: CommentStorage, legacy: CodePage) -> Option<Self> {
        let needle = text.trim().to_lowercase();
        (!needle.is_empty()).then(|| Self {
            needle,
            storage,
            legacy,
            folders: Arc::default(),
        })
    }

    /// The same text where comments are kept as `storage` says.
    #[must_use]
    pub fn with_storage(mut self, storage: CommentStorage, legacy: CodePage) -> Self {
        self.storage = storage;
        self.legacy = legacy;
        self.folders = Arc::default();
        self
    }

    /// The text searched for, in lower case.
    #[must_use]
    pub fn needle(&self) -> &str {
        &self.needle
    }

    /// Whether the comment of the local file or folder at `path` contains the
    /// text.
    #[must_use]
    pub fn matches(&self, path: &Path) -> bool {
        match self.storage {
            CommentStorage::Xattr => xattr::read(path)
                .ok()
                .flatten()
                .is_some_and(|comment| self.contains(&comment)),
            CommentStorage::DescriptIon => {
                let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
                    return false;
                };
                self.folder(dir)
                    .get_os(name)
                    .is_some_and(|comment| self.contains(comment))
            }
        }
    }

    fn contains(&self, comment: &str) -> bool {
        comment.to_lowercase().contains(&self.needle)
    }

    fn folder(&self, dir: &Path) -> Arc<FolderComments> {
        if let Some(known) = self
            .folders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(dir)
        {
            return Arc::clone(known);
        }
        let store = DescriptStore::new(&LocalVfs, self.legacy);
        let comments = Arc::new(
            store
                .read(&Location::local(dir), &CancelToken::default())
                .unwrap_or_default(),
        );
        let mut folders = self
            .folders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if folders.len() >= CACHE_FOLDERS {
            folders.clear();
        }
        folders.insert(dir.to_path_buf(), Arc::clone(&comments));
        comments
    }
}
