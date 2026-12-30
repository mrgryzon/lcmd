//! The file system of Azure Data Lake Storage Gen2 (`adls:`) and Azure Files
//! (`azfiles:`): the same [`CloudVfs`], but folders are real, so listing,
//! creating, renaming and deleting them are single requests of the services'
//! own REST APIs (`crate::rest::HierService`), without `object_store`.
//!
//! One service per storage account serves all its file systems or shares;
//! it is configured from the saved location ([`CloudVfs::configure`]) and
//! there is no anonymous access: an account nobody configured is an error that
//! says to open its saved location.
//!
//! Writes are not atomic (a file exists from the first chunk on), so the copy
//! engine writes a temporary sibling and renames it, which these services do
//! atomically.

use std::borrow::Cow;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use lcmd_core::i18n::gettext;
use lcmd_core::n_;
use lcmd_core::network::{CloudProvider, CloudUri, check_new_container_name};
use lcmd_core::property::{PropertyDescriptor, PropertyKey, PropertyType, PropertyValue};
use lcmd_core::vfs::{
    CaseSensitivity, DirectoryModel, FsInfo, FsKind, FsTraits, HiddenModel, NameLength, NameRules,
    PathStyle, PermissionModel, ReadSeek,
};
use lcmd_core::{Attrs, CancelToken, Entry, EntryKind, Location, Properties, VfsCaps, VfsError};

use crate::config::CloudConfig;
use crate::error::{self, Subject};
use crate::rest::{HierEntry, HierService, MAX_BODY};
use crate::vfs::{CloudVfs, Inner, Tuning};

/// The most bytes one Put Range of Azure Files takes.
const FILES_RANGE: usize = 4 * 1024 * 1024;

static ADLS_PROPERTIES: &[PropertyDescriptor] = &[
    PropertyDescriptor::new_static(
        "adls.etag",
        n_!("ETag"),
        PropertyType::Text,
        n_!("The entity tag of the file: changes whenever its content changes"),
    ),
    PropertyDescriptor::new_static(
        "adls.owner",
        n_!("Owner"),
        PropertyType::Text,
        n_!("The owner of the file or folder (an object id or a name)"),
    ),
    PropertyDescriptor::new_static(
        "adls.group",
        n_!("Group"),
        PropertyType::Text,
        n_!("The owning group of the file or folder"),
    ),
    PropertyDescriptor::new_static(
        "adls.permissions",
        n_!("Permissions"),
        PropertyType::Text,
        n_!("The POSIX permissions of the file or folder"),
    ),
];

static AZFILES_PROPERTIES: &[PropertyDescriptor] = &[PropertyDescriptor::new_static(
    "azfiles.etag",
    n_!("ETag"),
    PropertyType::Text,
    n_!("The entity tag of the file: changes whenever its content changes"),
)];

/// Whether `uri` is served by the services with real directories.
pub(crate) fn is_hierarchical(uri: &CloudUri) -> bool {
    uri.provider.is_hierarchical()
}

/// The URI of `location` when it belongs to Data Lake Storage or Azure Files.
pub(crate) fn hier_uri(location: &Location) -> Option<CloudUri> {
    let Location::Remote { uri } = location else {
        return None;
    };
    let (scheme, _) = uri.split_once("://")?;
    CloudProvider::from_scheme(scheme)
        .filter(|provider| provider.is_hierarchical())
        .and_then(|_| CloudUri::parse(uri).ok())
}

fn not_configured(uri: &CloudUri) -> VfsError {
    error::io_error(
        &uri.to_uri(),
        io::ErrorKind::NotConnected,
        gettext("Connect to the account first: open its saved location."),
    )
}

fn is_a_folder(uri: &CloudUri) -> VfsError {
    error::io_error(
        &uri.to_uri(),
        io::ErrorKind::IsADirectory,
        gettext("This is a folder, not a file."),
    )
}

fn dir_entry(uri: &CloudUri) -> Entry {
    Entry {
        name: name_of(uri),
        location: Location::Remote { uri: uri.to_uri() },
        kind: EntryKind::Dir,
        size: None,
        modified: None,
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra: Properties::default(),
    }
}

fn name_of(uri: &CloudUri) -> std::ffi::OsString {
    if uri.is_account_root() {
        return uri.default_name().into();
    }
    uri.name().unwrap_or(&uri.container).into()
}

/// The entry of `uri` as the service described it.
fn entry_of(uri: &CloudUri, described: &HierEntry) -> Entry {
    let namespace = uri.provider.kind();
    let extra = if described.props.is_empty() {
        Properties::default()
    } else {
        Properties::from_iter(described.props.iter().map(|(key, value)| {
            (
                PropertyKey::new(format!("{namespace}.{key}")),
                PropertyValue::text(value.as_str()),
            )
        }))
    };
    Entry {
        name: name_of(uri),
        location: Location::Remote { uri: uri.to_uri() },
        kind: if described.dir {
            EntryKind::Dir
        } else {
            EntryKind::File
        },
        size: (!described.dir).then_some(described.size),
        modified: described.modified,
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra,
    }
}

/// The size of one chunk of a write.
fn chunk_size(provider: CloudProvider, tuning: &Tuning) -> usize {
    let part = tuning.part_size.max(1);
    match provider {
        CloudProvider::AzureFiles => part.min(FILES_RANGE),
        _ => part,
    }
}

impl CloudVfs {
    /// The service of the account of `uri`.
    fn hier(&self, uri: &CloudUri) -> Result<HierService, VfsError> {
        self.inner
            .hier
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&uri.account_root().to_uri())
            .cloned()
            .ok_or_else(|| {
                if self.is_held(uri) || self.is_held(&uri.account_root()) {
                    crate::vfs::not_connected(uri)
                } else {
                    not_configured(uri)
                }
            })
    }

    /// Configures the account of `location` (it serves all its file systems
    /// or shares).
    pub(crate) fn hier_configure(
        &self,
        location: &CloudUri,
        config: &CloudConfig,
    ) -> Result<(), VfsError> {
        let service = config
            .hier_service(location)
            .map_err(|error| error::map_rest(location, Subject::Root, &error))?;
        let root = location.account_root();
        self.inner
            .hier
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(root.to_uri(), service);
        if location.is_account_root() {
            lcmd_core::network::set_cloud_account_browsable(&root, true);
        }
        Ok(())
    }

    /// Forgets the account of `location` (its other locations stay usable
    /// only until the account itself is forgotten: the service is shared).
    pub(crate) fn hier_forget(&self, location: &CloudUri) {
        if location.is_account_root() {
            self.inner
                .hier
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&location.to_uri());
            lcmd_core::network::set_cloud_account_browsable(location, false);
        }
    }

    pub(crate) fn hier_is_configured(&self, location: &CloudUri) -> bool {
        self.inner
            .hier
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&location.account_root().to_uri())
    }

    /// Lists the root of the file system or share of `uri` (the file systems
    /// or shares, at the account level) once.
    pub(crate) fn hier_check(&self, uri: &CloudUri, cancel: &CancelToken) -> Result<(), VfsError> {
        if uri.is_account_root() {
            return self.hier_containers(uri, cancel).map(|_| ());
        }
        let mut root = uri.clone();
        root.key.clear();
        self.hier_list(&root, cancel).map(|_| ())
    }

    fn hier_containers(
        &self,
        uri: &CloudUri,
        cancel: &CancelToken,
    ) -> Result<Vec<String>, VfsError> {
        let service = self.hier(uri)?;
        self.inner
            .run(Some(cancel), async move { service.list_containers().await })?
            .map_err(|error| error::map_rest(uri, Subject::Entry, &error))
    }

    fn hier_list(&self, uri: &CloudUri, cancel: &CancelToken) -> Result<Vec<HierEntry>, VfsError> {
        let service = self.hier(uri)?;
        let (container, key) = (uri.container.clone(), uri.key.clone());
        let subject = if uri.is_root() {
            Subject::Root
        } else {
            Subject::Entry
        };
        self.inner
            .run(
                Some(cancel),
                async move { service.list(&container, &key).await },
            )?
            .map_err(|error| error::map_rest(uri, subject, &error))
    }

    fn hier_stat_uri(
        &self,
        uri: &CloudUri,
        cancel: Option<&CancelToken>,
    ) -> Result<Option<HierEntry>, VfsError> {
        let service = self.hier(uri)?;
        let (container, key) = (uri.container.clone(), uri.key.clone());
        self.inner
            .run(cancel, async move { service.stat(&container, &key).await })?
            .map_err(|error| error::map_rest(uri, Subject::Entry, &error))
    }

    pub(crate) fn hier_info(&self, uri: &CloudUri) -> FsInfo {
        let provider = uri.provider;
        if uri.is_account_root() {
            return account_info(provider);
        }
        let files = provider == CloudProvider::AzureFiles;
        FsInfo {
            kind: FsKind::from_static(provider.kind()),
            label: Cow::Borrowed(provider.fs_label()),
            caps: VfsCaps::READ
                | VfsCaps::WRITE
                | VfsCaps::RENAME
                | VfsCaps::CREATE_DIR
                | VfsCaps::REMOVE
                | VfsCaps::SEEK,
            traits: FsTraits {
                // Azure Files is case-insensitive like the Windows file
                // systems whose rules it follows; Data Lake is case-sensitive.
                case: if files {
                    CaseSensitivity::InsensitivePreserving
                } else {
                    CaseSensitivity::Sensitive
                },
                path_style: PathStyle::ObjectKey,
                names: NameRules {
                    max_length: Some(NameLength::Bytes(255)),
                    forbidden_chars: Cow::Borrowed(if files { "\"\\/:|<>*?\0" } else { "\\/\0" }),
                    forbid_control_chars: true,
                    reserved_names: Cow::Borrowed(&[]),
                    forbid_trailing_dot_or_space: files,
                },
                directories: DirectoryModel::Real,
                hidden: HiddenModel::DotPrefix,
                permissions: PermissionModel::None,
                mtime_resolution: Duration::from_secs(1),
                max_file_size: Some(if files {
                    // 4 TiB per file.
                    4 * 1024 * 1024 * 1024 * 1024
                } else {
                    // Data Lake appends are limited to 50,000 per file.
                    50_000 * self.inner.tuning.part_size.max(1) as u64
                }),
            },
            properties: Arc::from(if files {
                AZFILES_PROPERTIES
            } else {
                ADLS_PROPERTIES
            }),
            read_only: None,
        }
    }

    pub(crate) fn hier_read_dir(
        &self,
        uri: &CloudUri,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        if uri.is_account_root() {
            let names = self.hier_containers(uri, cancel)?;
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            sink(
                names
                    .iter()
                    .filter_map(|name| uri.child(name))
                    .map(|child| dir_entry(&child))
                    .collect(),
            );
            return Ok(());
        }
        let listed = self.hier_list(uri, cancel)?;
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        sink(
            listed
                .iter()
                .filter_map(|described| {
                    uri.child(&described.name)
                        .map(|child| entry_of(&child, described))
                })
                .collect(),
        );
        Ok(())
    }

    pub(crate) fn hier_stat(
        &self,
        uri: &CloudUri,
        cancel: &CancelToken,
    ) -> Result<Entry, VfsError> {
        if uri.is_root() {
            return Ok(dir_entry(uri));
        }
        match self.hier_stat_uri(uri, Some(cancel))? {
            Some(described) => Ok(entry_of(uri, &described)),
            None => Err(VfsError::NotFound(uri.to_uri())),
        }
    }

    pub(crate) fn hier_open_read(
        &self,
        uri: &CloudUri,
        cancel: &CancelToken,
    ) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        if uri.is_root() {
            return Err(is_a_folder(uri));
        }
        let Some(described) = self.hier_stat_uri(uri, Some(cancel))? else {
            return Err(VfsError::NotFound(uri.to_uri()));
        };
        if described.dir {
            return Err(is_a_folder(uri));
        }
        Ok(Box::new(HierReader {
            inner: self.inner.clone(),
            service: self.hier(uri)?,
            uri: uri.clone(),
            size: described.size,
            position: 0,
            buffer: Bytes::new(),
            buffer_start: 0,
            next_chunk: self.inner.tuning.min_read_chunk.max(1),
            cancel: cancel.clone(),
        }))
    }

    pub(crate) fn hier_open_write(
        &self,
        uri: &CloudUri,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        if uri.is_root() {
            return Err(is_a_folder(uri));
        }
        Ok(Box::new(HierWriter {
            inner: self.inner.clone(),
            service: self.hier(uri)?,
            uri: uri.clone(),
            chunk: chunk_size(uri.provider, &self.inner.tuning),
            buffer: Vec::new(),
            offset: 0,
            created: false,
            committed: false,
        }))
    }

    pub(crate) fn hier_create_dir(&self, uri: &CloudUri) -> Result<(), VfsError> {
        if uri.is_account_root() {
            return Err(VfsError::already_exists(&uri.to_uri()));
        }
        let service = self.hier(uri)?;
        if uri.is_root() {
            check_new_container_name(uri.provider, &uri.container).map_err(|problem| {
                error::io_error(
                    &uri.to_uri(),
                    io::ErrorKind::InvalidInput,
                    problem.translated(),
                )
            })?;
            if self
                .hier_containers(uri, &CancelToken::default())?
                .contains(&uri.container)
            {
                return Err(VfsError::already_exists(&uri.to_uri()));
            }
            let name = uri.container.clone();
            return self
                .inner
                .run(None, async move { service.create_container(&name).await })?
                .map_err(|error| error::map_rest(uri, Subject::Root, &error));
        }
        // Data Lake would answer success for an existing folder.
        if self.hier_stat_uri(uri, None)?.is_some() {
            return Err(VfsError::already_exists(&uri.to_uri()));
        }
        let (container, key) = (uri.container.clone(), uri.key.clone());
        self.inner
            .run(
                None,
                async move { service.create_dir(&container, &key).await },
            )?
            .map_err(|error| error::map_rest(uri, Subject::Entry, &error))
    }

    pub(crate) fn hier_create_file(&self, uri: &CloudUri) -> Result<(), VfsError> {
        if uri.is_root() {
            return Err(VfsError::already_exists(&uri.to_uri()));
        }
        if self.hier_stat_uri(uri, None)?.is_some() {
            return Err(VfsError::already_exists(&uri.to_uri()));
        }
        let mut writer = self.hier_open_write(uri)?;
        writer
            .flush()
            .map_err(|error| VfsError::from_io(&uri.to_uri(), error))
    }

    pub(crate) fn hier_remove(&self, uri: &CloudUri, recursive: bool) -> Result<(), VfsError> {
        let cancel = CancelToken::default();
        if uri.is_account_root() {
            return Err(error::io_error(
                &uri.to_uri(),
                io::ErrorKind::Unsupported,
                gettext("The account itself cannot be deleted here."),
            ));
        }
        let service = self.hier(uri)?;
        if uri.is_root() {
            if !recursive && !self.hier_list(uri, &cancel)?.is_empty() {
                return Err(error::io_error(
                    &uri.to_uri(),
                    io::ErrorKind::DirectoryNotEmpty,
                    gettext("The folder is not empty."),
                ));
            }
            let name = uri.container.clone();
            return self
                .inner
                .run(Some(&cancel), async move {
                    service.delete_container(&name).await
                })?
                .map_err(|error| error::map_rest(uri, Subject::Root, &error));
        }
        let Some(described) = self.hier_stat_uri(uri, Some(&cancel))? else {
            return Err(VfsError::NotFound(uri.to_uri()));
        };
        let (container, key, dir) = (uri.container.clone(), uri.key.clone(), described.dir);
        self.inner
            .run(Some(&cancel), async move {
                service.delete(&container, &key, dir, recursive).await
            })?
            .map_err(|error| error::map_rest(uri, Subject::Entry, &error))
    }

    /// One request: a rename within a file system or share is atomic, for
    /// files and folders.
    pub(crate) fn hier_rename(&self, from: &CloudUri, to: &CloudUri) -> Result<(), VfsError> {
        if from.store_id() != to.store_id() || from.is_root() || to.is_root() {
            return Err(VfsError::Unsupported);
        }
        let Some(source) = self.hier_stat_uri(from, None)? else {
            return Err(VfsError::NotFound(from.to_uri()));
        };
        // Azure Files compares names without case: renaming only the case of
        // a name is a rename, not a collision.
        let case_only = from.provider == CloudProvider::AzureFiles
            && from.key.to_lowercase() == to.key.to_lowercase();
        if !case_only && self.hier_stat_uri(to, None)?.is_some() {
            return Err(VfsError::already_exists(&to.to_uri()));
        }
        let service = self.hier(from)?;
        let (container, source_key, target_key) =
            (from.container.clone(), from.key.clone(), to.key.clone());
        self.inner
            .run(None, async move {
                service
                    .rename(&container, &source_key, &target_key, source.dir)
                    .await
            })?
            .map_err(|error| error::map_rest(from, Subject::Entry, &error))
    }
}

/// The account level: the file systems or shares are its folders.
fn account_info(provider: CloudProvider) -> FsInfo {
    FsInfo {
        kind: FsKind::from_static(provider.kind()),
        label: Cow::Borrowed(provider.account_label()),
        caps: VfsCaps::READ | VfsCaps::CREATE_DIR | VfsCaps::REMOVE,
        traits: FsTraits {
            path_style: PathStyle::ObjectKey,
            names: NameRules {
                max_length: Some(NameLength::Bytes(63)),
                forbidden_chars: Cow::Borrowed("/\0"),
                forbid_control_chars: true,
                reserved_names: Cow::Borrowed(&[]),
                forbid_trailing_dot_or_space: false,
            },
            directories: DirectoryModel::Real,
            hidden: HiddenModel::DotPrefix,
            permissions: PermissionModel::None,
            mtime_resolution: Duration::from_secs(1),
            ..FsTraits::posix()
        },
        properties: Arc::from(Vec::<PropertyDescriptor>::new()),
        read_only: None,
    }
}

/// Reads a file in ranges: a small one after opening or seeking, doubling
/// while the reads are sequential.
struct HierReader {
    inner: Arc<Inner>,
    service: HierService,
    uri: CloudUri,
    size: u64,
    position: u64,
    buffer: Bytes,
    buffer_start: u64,
    next_chunk: usize,
    cancel: CancelToken,
}

impl HierReader {
    fn buffer_end(&self) -> u64 {
        self.buffer_start + self.buffer.len() as u64
    }

    fn fill(&mut self) -> io::Result<()> {
        let sequential = !self.buffer.is_empty() && self.position == self.buffer_end();
        let tuning = self.inner.tuning;
        let largest = tuning.max_read_chunk.clamp(1, MAX_BODY);
        self.next_chunk = if sequential {
            self.next_chunk.saturating_mul(2).min(largest)
        } else {
            tuning.min_read_chunk.clamp(1, largest)
        };
        let start = self.position;
        let end = start.saturating_add(self.next_chunk as u64).min(self.size);
        let (service, container, key) = (
            self.service.clone(),
            self.uri.container.clone(),
            self.uri.key.clone(),
        );
        let bytes = self
            .inner
            .run(Some(&self.cancel), async move {
                service.read(&container, &key, start, end).await
            })
            .map_err(error::into_io)?
            .map_err(|failure| {
                error::into_io(error::map_rest(&self.uri, Subject::Entry, &failure))
            })?;
        if bytes.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                gettext("the file is shorter than its listed size"),
            ));
        }
        self.buffer = bytes;
        self.buffer_start = start;
        Ok(())
    }
}

impl Read for HierReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() || self.position >= self.size {
            return Ok(0);
        }
        if self.position < self.buffer_start || self.position >= self.buffer_end() {
            self.fill()?;
        }
        let offset = usize::try_from(self.position - self.buffer_start)
            .map_err(|_| io::Error::other("read offset out of range"))?;
        let available = &self.buffer[offset..];
        let count = available.len().min(output.len());
        output[..count].copy_from_slice(&available[..count]);
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for HierReader {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let target = match position {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self.size.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        };
        let target = target.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid seek to a negative or overflowing position",
            )
        })?;
        self.position = target;
        Ok(target)
    }
}

/// Writes a file chunk by chunk: the file is created with the first chunk (or
/// at the flush, when empty), every full chunk is sent as it fills (memory
/// stays at one chunk) and the flush sends the rest and commits. A writer
/// dropped before its flush deletes the partial file.
struct HierWriter {
    inner: Arc<Inner>,
    service: HierService,
    uri: CloudUri,
    chunk: usize,
    buffer: Vec<u8>,
    /// Bytes sent so far.
    offset: u64,
    created: bool,
    committed: bool,
}

impl HierWriter {
    fn fail(&self, failure: &crate::rest::RestError) -> io::Error {
        error::into_io(error::map_rest(&self.uri, Subject::Entry, failure))
    }

    fn ensure_created(&mut self) -> io::Result<()> {
        if self.created {
            return Ok(());
        }
        let (service, container, key) = (
            self.service.clone(),
            self.uri.container.clone(),
            self.uri.key.clone(),
        );
        self.inner
            .run(
                None,
                async move { service.create_file(&container, &key).await },
            )
            .map_err(error::into_io)?
            .map_err(|failure| self.fail(&failure))?;
        self.created = true;
        Ok(())
    }

    /// Sends the first `count` buffered bytes.
    fn send(&mut self, count: usize) -> io::Result<()> {
        self.ensure_created()?;
        let rest = self.buffer.split_off(count);
        let data = Bytes::from(std::mem::replace(&mut self.buffer, rest));
        let length = data.len() as u64;
        let (service, container, key, offset) = (
            self.service.clone(),
            self.uri.container.clone(),
            self.uri.key.clone(),
            self.offset,
        );
        self.inner
            .run(None, async move {
                service.write(&container, &key, offset, data).await
            })
            .map_err(error::into_io)?
            .map_err(|failure| self.fail(&failure))?;
        self.offset += length;
        Ok(())
    }

    fn commit(&mut self) -> io::Result<()> {
        self.ensure_created()?;
        while !self.buffer.is_empty() {
            let count = self.buffer.len().min(self.chunk);
            self.send(count)?;
        }
        let (service, container, key, length) = (
            self.service.clone(),
            self.uri.container.clone(),
            self.uri.key.clone(),
            self.offset,
        );
        self.inner
            .run(None, async move {
                service.finish(&container, &key, length).await
            })
            .map_err(error::into_io)?
            .map_err(|failure| self.fail(&failure))
    }

    /// Deletes the partial file (best effort).
    fn abort(&mut self) {
        self.buffer = Vec::new();
        if std::mem::take(&mut self.created) {
            let (service, container, key) = (
                self.service.clone(),
                self.uri.container.clone(),
                self.uri.key.clone(),
            );
            let _ = self.inner.run(None, async move {
                service.delete(&container, &key, false, false).await
            });
        }
    }
}

impl Write for HierWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.committed {
            return Err(io::Error::other(gettext(
                "the file was already uploaded; it cannot be written to again",
            )));
        }
        self.buffer.extend_from_slice(data);
        while self.buffer.len() >= self.chunk {
            if let Err(failure) = self.send(self.chunk) {
                self.abort();
                self.committed = true;
                return Err(failure);
            }
        }
        Ok(data.len())
    }

    /// Sends what is left and commits the file (once; later flushes do
    /// nothing).
    fn flush(&mut self) -> io::Result<()> {
        if self.committed {
            return Ok(());
        }
        self.committed = true;
        let result = self.commit();
        if result.is_err() {
            self.abort();
        }
        result
    }
}

impl Drop for HierWriter {
    fn drop(&mut self) {
        if !self.committed {
            self.abort();
        }
    }
}
