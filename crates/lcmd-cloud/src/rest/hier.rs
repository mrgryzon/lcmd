//! The services with real directories (Azure Data Lake Storage Gen2 on its
//! dfs endpoint, Azure Files shares): one set of operations over both, so
//! that the file system on top of them (`crate::hier`) is written once.

use std::sync::Arc;
use std::time::SystemTime;

use bytes::Bytes;

use super::{DfsService, FilesService, RestError};

/// The most entries one folder listing may have (a hostile or broken server
/// must not make the app allocate without limit).
pub(crate) const MAX_ENTRIES: usize = 200_000;

/// The longest property text kept.
const MAX_PROPERTY: usize = 256;

/// One file or folder as the service describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HierEntry {
    /// The last name of the path.
    pub(crate) name: String,
    pub(crate) dir: bool,
    pub(crate) size: u64,
    pub(crate) modified: Option<SystemTime>,
    /// Further properties (`etag`, `owner`, `group`, `permissions`), by the
    /// suffix of their property key.
    pub(crate) props: Vec<(&'static str, String)>,
}

impl HierEntry {
    /// Adds a property when the service sent a usable value.
    pub(crate) fn prop(&mut self, key: &'static str, value: &str) {
        let value = value.trim().trim_matches('"');
        if !value.is_empty() && !value.chars().any(char::is_control) {
            let value = match value.char_indices().nth(MAX_PROPERTY) {
                Some((index, _)) => &value[..index],
                None => value,
            };
            self.props.push((key, value.to_owned()));
        }
    }
}

/// The path `parent/name` (`parent` is empty for the root of a container).
pub(crate) fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

/// One account of a service with real directories. A `container` is a file
/// system (Data Lake) or a share (Azure Files); a path is `a/b/c` without a
/// leading or trailing `/`, empty for the root.
#[derive(Clone, Debug)]
pub(crate) enum HierService {
    Dfs(Arc<DfsService>),
    Files(Arc<FilesService>),
}

impl HierService {
    pub(crate) async fn list_containers(&self) -> Result<Vec<String>, RestError> {
        match self {
            Self::Dfs(service) => service.list_filesystems().await,
            Self::Files(service) => service.list_shares().await,
        }
    }

    pub(crate) async fn create_container(&self, name: &str) -> Result<(), RestError> {
        match self {
            Self::Dfs(service) => service.create_filesystem(name).await,
            Self::Files(service) => service.create_share(name).await,
        }
    }

    pub(crate) async fn delete_container(&self, name: &str) -> Result<(), RestError> {
        match self {
            Self::Dfs(service) => service.delete_filesystem(name).await,
            Self::Files(service) => service.delete_share(name).await,
        }
    }

    /// The entries directly inside the folder `path`.
    pub(crate) async fn list(
        &self,
        container: &str,
        path: &str,
    ) -> Result<Vec<HierEntry>, RestError> {
        match self {
            Self::Dfs(service) => service.list(container, path).await,
            Self::Files(service) => service.list(container, path).await,
        }
    }

    /// The file or folder at `path` (`None` when there is none).
    pub(crate) async fn stat(
        &self,
        container: &str,
        path: &str,
    ) -> Result<Option<HierEntry>, RestError> {
        match self {
            Self::Dfs(service) => service.stat(container, path).await,
            Self::Files(service) => service.stat(container, path).await,
        }
    }

    pub(crate) async fn create_dir(&self, container: &str, path: &str) -> Result<(), RestError> {
        match self {
            Self::Dfs(service) => service.create_dir(container, path).await,
            Self::Files(service) => service.create_dir(container, path).await,
        }
    }

    /// Creates (or empties) the file at `path`; the content follows with
    /// [`HierService::write`] and [`HierService::finish`].
    pub(crate) async fn create_file(&self, container: &str, path: &str) -> Result<(), RestError> {
        match self {
            Self::Dfs(service) => service.create_file(container, path).await,
            Self::Files(service) => service.create_file(container, path).await,
        }
    }

    /// Writes `data` at `offset` of the file at `path` (sequentially: each
    /// chunk starts where the last ended).
    pub(crate) async fn write(
        &self,
        container: &str,
        path: &str,
        offset: u64,
        data: Bytes,
    ) -> Result<(), RestError> {
        match self {
            Self::Dfs(service) => service.append(container, path, offset, data).await,
            Self::Files(service) => service.put_range(container, path, offset, data).await,
        }
    }

    /// Commits a file of `length` bytes written with [`HierService::write`].
    pub(crate) async fn finish(
        &self,
        container: &str,
        path: &str,
        length: u64,
    ) -> Result<(), RestError> {
        match self {
            Self::Dfs(service) => service.flush(container, path, length).await,
            // Every range is committed as it is written.
            Self::Files(_) => Ok(()),
        }
    }

    /// The bytes `start..end` of the file at `path` (fewer at its end).
    pub(crate) async fn read(
        &self,
        container: &str,
        path: &str,
        start: u64,
        end: u64,
    ) -> Result<Bytes, RestError> {
        match self {
            Self::Dfs(service) => service.read(container, path, start, end).await,
            Self::Files(service) => service.read(container, path, start, end).await,
        }
    }

    /// Deletes the file or folder at `path`. A folder must be empty unless
    /// `recursive`. A path that is gone counts as deleted.
    pub(crate) async fn delete(
        &self,
        container: &str,
        path: &str,
        dir: bool,
        recursive: bool,
    ) -> Result<(), RestError> {
        match self {
            Self::Dfs(service) => service.delete(container, path, recursive).await,
            Self::Files(service) => service.delete(container, path, dir, recursive).await,
        }
    }

    /// Renames the file or folder `from` to `to` in one request.
    pub(crate) async fn rename(
        &self,
        container: &str,
        from: &str,
        to: &str,
        dir: bool,
    ) -> Result<(), RestError> {
        match self {
            Self::Dfs(service) => service.rename(container, from, to).await,
            Self::Files(service) => service.rename(container, from, to, dir).await,
        }
    }
}
